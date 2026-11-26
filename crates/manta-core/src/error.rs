//! Error types shared across all Manta crates.

use thiserror::Error;

/// Canonical result type for Manta core and driver operations.
pub type Result<T> = std::result::Result<T, MantaError>;

/// Domain error enum covering connection, policy, approval, and driver failures.
#[derive(Debug, Error)]
pub enum MantaError {
    /// Failure establishing or maintaining a database or tunnel connection.
    #[error("connection error: {0}")]
    Connection(String),

    /// Authentication or credential resolution failure.
    #[error("authentication error: {0}")]
    Auth(String),

    /// SSH server host key is not present in any known_hosts file or the trust store.
    #[error("unknown SSH host key for {host}:{port} ({fingerprint})")]
    SshHostKeyUnknown {
        host: String,
        port: u16,
        fingerprint: String,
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
}
