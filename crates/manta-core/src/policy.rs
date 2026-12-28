//! Shared execution policy applied before any SQL reaches a database driver.

use crate::classifier::{Classification, QueryClassifier, StatementKind};
use crate::connection::{AccessMode, EngineKind};
use crate::engine_spec::ClassifierKind;
use crate::error::{MantaError, Result};

/// What the caller intends the statement to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionIntent {
    /// Read-only entry point (`manta query`).
    Read,
    /// Mutating entry point (`manta mutate`).
    Mutate,
}

/// Outcome of a successful policy check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyDecision {
    /// Run immediately.
    Allow(Classification),
    /// Run only after explicit user approval.
    NeedsApproval(Classification),
    /// Run immediately; the connection is configured to auto-approve mutations.
    AutoApprove(Classification),
}

/// Classifies `input` and decides whether it may run for the given access mode and intent.
pub fn check_execution(
    engine: EngineKind,
    access: AccessMode,
    intent: ExecutionIntent,
    input: &str,
) -> Result<PolicyDecision> {
    let classification = QueryClassifier::classify(engine, input);

    if classification.kind == StatementKind::SessionSwitch {
        let advice = match engine.spec().classifier {
            ClassifierKind::Sql | ClassifierKind::MongoMql => {
                "each run uses an arbitrary pooled connection, so session state would not persist. \
                 Choose another worktree instead of using `USE`/`SET`"
            }
            ClassifierKind::RedisCli => {
                "Manta cannot run it on a shared connection. The database is chosen with the worktree"
            }
        };
        return Err(MantaError::SessionSwitchBlocked(format!(
            "{}; {advice}",
            classification.reason
        )));
    }

    match intent {
        ExecutionIntent::Read => {
            if classification.is_read_only() {
                Ok(PolicyDecision::Allow(classification))
            } else {
                Err(MantaError::QueryRejected(format!(
                    "statement is not read-only ({}); use `manta mutate` for writes",
                    classification.reason
                )))
            }
        }
        ExecutionIntent::Mutate => {
            if classification.is_read_only() {
                return Err(MantaError::QueryRejected(
                    "statement is read-only; use `manta query` for reads".to_string(),
                ));
            }
            match access {
                AccessMode::ReadOnly => Err(MantaError::ReadOnlyBlocked(format!(
                    "connection is read-only ({})",
                    classification.reason
                ))),
                AccessMode::AutoApprove => Ok(PolicyDecision::AutoApprove(classification)),
                AccessMode::ApprovalRequired => Ok(PolicyDecision::NeedsApproval(classification)),
            }
        }
    }
}
