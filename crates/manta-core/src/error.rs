//! Error types shared across all Manta crates.

use std::fmt;

use thiserror::Error;

/// Canonical result type for Manta core and driver operations.
pub type Result<T> = std::result::Result<T, MantaError>;

/// Domain error enum covering connection, policy, approval, and driver failures.
///
/// `Debug` is hand-written so it shows the same host-key fields as `Display`
/// (host, port, fingerprint) and never the raw key.
#[derive(Error)]
pub enum MantaError {
    /// Failure establishing or maintaining a database or tunnel connection.
    #[error("connection error: {0}")]
    Connection(String),

    /// Authentication or credential resolution failure.
    #[error("authentication error: {0}")]
    Auth(String),

    /// SSH server host key is not present in any known_hosts file or the trust store.
    ///
    /// `public_key_openssh` is the presented key (e.g. `ssh-ed25519 AAAA...`), ready
    /// to pass to `SshTunnelManager::trust_host_key` once the user accepts it.
    #[error("unknown SSH host key for {host}:{port} ({fingerprint})")]
    SshHostKeyUnknown {
        host: String,
        port: u16,
        fingerprint: String,
        public_key_openssh: String,
    },

    /// SSH server host key differs from the recorded key (possible MITM).
    #[error("SSH host key MISMATCH for {host}:{port} ({fingerprint})")]
    SshHostKeyMismatch {
        host: String,
        port: u16,
        fingerprint: String,
    },

    /// Query validation or execution policy rejected the statement.
    #[error("query rejected: {0}")]
    QueryRejected(String),

    /// Write or mutating query attempted against a read-only connection.
    #[error("operation blocked in read-only mode: {0}")]
    ReadOnlyBlocked(String),

    /// Statement changes pooled-connection session state, which is unsafe to run.
    #[error("session switch blocked: {0}")]
    SessionSwitchBlocked(String),

    /// User explicitly rejected a guarded write/destructive action.
    #[error("approval rejected: {0}")]
    ApprovalRejected(String),

    /// Guarded approval request timed out before a user decision arrived.
    #[error("approval timed out: {0}")]
    ApprovalTimedOut(String),

    /// Approval exists but is not in the state required for the operation.
    #[error("approval not pending: {0}")]
    ApprovalNotPending(String),

    /// No approval record exists with the given identifier.
    #[error("approval not found: {0}")]
    ApprovalNotFound(String),

    /// Requested engine, feature, or operation is not supported.
    #[error("unsupported operation: {0}")]
    Unsupported(String),

    /// Underlying database driver reported an error.
    #[error("driver error: {0}")]
    Driver(String),

    /// Filesystem or transport I/O error.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    /// Operation was cancelled before completion.
    #[error("operation cancelled")]
    Cancelled,

    /// An agent read ran past its connection's agent query timeout and was cancelled.
    #[error(
        "query timed out after {secs}s (agent query timeout for connection \"{connection}\"; change it in the connection settings)"
    )]
    QueryTimedOut { secs: u32, connection: String },
}

impl fmt::Debug for MantaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let tuple = |f: &mut fmt::Formatter<'_>, name: &str, value: &dyn fmt::Debug| {
            f.debug_tuple(name).field(value).finish()
        };
        match self {
            Self::Connection(m) => tuple(f, "Connection", m),
            Self::Auth(m) => tuple(f, "Auth", m),
            Self::SshHostKeyUnknown {
                host,
                port,
                fingerprint,
                ..
            } => f
                .debug_struct("SshHostKeyUnknown")
                .field("host", host)
                .field("port", port)
                .field("fingerprint", fingerprint)
                .finish_non_exhaustive(),
            Self::SshHostKeyMismatch {
                host,
                port,
                fingerprint,
            } => f
                .debug_struct("SshHostKeyMismatch")
                .field("host", host)
                .field("port", port)
                .field("fingerprint", fingerprint)
                .finish(),
            Self::QueryRejected(m) => tuple(f, "QueryRejected", m),
            Self::ReadOnlyBlocked(m) => tuple(f, "ReadOnlyBlocked", m),
            Self::SessionSwitchBlocked(m) => tuple(f, "SessionSwitchBlocked", m),
            Self::ApprovalRejected(m) => tuple(f, "ApprovalRejected", m),
            Self::ApprovalTimedOut(m) => tuple(f, "ApprovalTimedOut", m),
            Self::ApprovalNotPending(m) => tuple(f, "ApprovalNotPending", m),
            Self::ApprovalNotFound(m) => tuple(f, "ApprovalNotFound", m),
            Self::Unsupported(m) => tuple(f, "Unsupported", m),
            Self::Driver(m) => tuple(f, "Driver", m),
            Self::Io(e) => tuple(f, "Io", e),
            Self::Cancelled => f.write_str("Cancelled"),
            Self::QueryTimedOut { secs, connection } => f
                .debug_struct("QueryTimedOut")
                .field("secs", secs)
                .field("connection", connection)
                .finish(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::MantaError;

    #[test]
    fn unknown_host_key_debug_and_display_omit_the_raw_key() {
        let err = MantaError::SshHostKeyUnknown {
            host: "bastion".into(),
            port: 22,
            fingerprint: "SHA256:abc".into(),
            public_key_openssh: "ssh-ed25519 AAAAC3NzaRAWKEY".into(),
        };
        for text in [format!("{err:?}"), err.to_string()] {
            assert!(text.contains("bastion"), "{text}");
            assert!(text.contains("SHA256:abc"), "{text}");
            assert!(!text.contains("RAWKEY"), "{text}");
        }
        assert_eq!(
            format!("{:?}", MantaError::Driver("boom".into())),
            "Driver(\"boom\")"
        );
    }
}
