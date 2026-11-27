//! Request dispatch: auth, policy, driver calls and approval flow.

use std::sync::Arc;
use std::time::Duration;

use manta_core::approval::{ApprovalPreview, ApprovalRequest, ApprovalState};
use manta_core::connection::{AccessMode, WorktreeKey};
use manta_core::ipc::{
    BridgeMethod, BridgeRequest, BridgeResponse, MutateOutcome, StatusPayload, UiEvent,
};
use manta_core::policy::{ExecutionIntent, PolicyDecision, check_execution};
use manta_core::{MantaError, Result};
use serde_json::Value;

use crate::{SessionScope, Shared};

const DEFAULT_QUERY_LIMIT: usize = 1000;
const PREVIEW_LIMIT: usize = 50;
const NOT_FOUND_MESSAGE: &str = "approval not found";
/// Suffix of the audit outcome when the agent session closed while its approved write ran.
const SESSION_CLOSED: &str = "session closed";

pub(crate) async fn handle(shared: &Arc<Shared>, req: BridgeRequest) -> BridgeResponse {
    let Some(scope) = shared.tokens.lookup(&req.token) else {
        return BridgeResponse::failure(req.id, "auth", "invalid or missing session token");
    };
    match dispatch(shared, &scope, &req.token, req.method).await {
        Ok(data) => BridgeResponse::success(req.id, data),
        Err(e) => {
            let (code, message) = map_error(&e);
            BridgeResponse::failure(req.id, code, message)
        }
    }
}

fn map_error(e: &MantaError) -> (&'static str, String) {
    match e {
        MantaError::Auth(_) => ("auth", e.to_string()),
        MantaError::QueryRejected(_) => ("query_rejected", e.to_string()),
        MantaError::SessionSwitchBlocked(_) => ("session_switch_blocked", e.to_string()),
        MantaError::ReadOnlyBlocked(_) => ("read_only_blocked", e.to_string()),
        MantaError::SshHostKeyUnknown { .. } => ("ssh_host_key_unknown", e.to_string()),
        MantaError::SshHostKeyMismatch { .. } => ("ssh_host_key_mismatch", e.to_string()),
        // Same body for unknown ids and ids owned by other sessions: no existence oracle.
        MantaError::ApprovalNotFound(_) => ("approval_not_found", NOT_FOUND_MESSAGE.to_string()),
        MantaError::Unsupported(_) | MantaError::ApprovalNotPending(_) => {
            ("bad_request", e.to_string())
        }
        _ => ("driver", e.to_string()),
    }
}

fn json<T: serde::Serialize>(v: &T) -> Result<Value> {
    serde_json::to_value(v).map_err(|e| MantaError::Driver(format!("serialize response: {e}")))
}

fn worktree(scope: &SessionScope) -> WorktreeKey {
    WorktreeKey::new(scope.connection_id.clone(), scope.database.clone())
}

fn clamp_wait(shared: &Shared, wait_secs: Option<u64>) -> Duration {
    let cfg = &shared.config;
    wait_secs
        .map(Duration::from_secs)
        .unwrap_or(cfg.default_wait)
        .max(Duration::from_secs(1))
        .min(cfg.max_wait)
}

async fn dispatch(
    shared: &Arc<Shared>,
    scope: &SessionScope,
    token: &str,
    method: BridgeMethod,
) -> Result<Value> {
    match method {
        BridgeMethod::Status => json(&StatusPayload {
            connection_name: scope.connection_name.clone(),
            engine: scope.engine,
            database: scope.database.clone(),
            access_mode: scope.access_mode,
            env_tag: scope.env_tag,
        }),
        BridgeMethod::Schema { object } => {
            let driver = shared.drivers.driver(&scope.connection_id).await?;
            json(
                &driver
                    .get_schema(&scope.database, object.as_deref())
                    .await?,
            )
        }
        BridgeMethod::Query {
            query,
            limit,
            open_tab,
        } => {
            check_execution(
                scope.engine,
                scope.access_mode,
                ExecutionIntent::Read,
                &query,
            )?;
            let driver = shared.drivers.driver(&scope.connection_id).await?;
            let result = driver
                .execute_read(&scope.database, &query, limit.or(Some(DEFAULT_QUERY_LIMIT)))
                .await?;
            if open_tab {
                let _ = shared.events.send(UiEvent::OpenQueryResultTab {
                    worktree: worktree(scope),
                    title: query.chars().take(60).collect(),
                    result: result.clone(),
                });
            }
            json(&result)
        }
        BridgeMethod::Open { target } => {
            let _ = shared.events.send(UiEvent::OpenObjectTab {
                worktree: worktree(scope),
                object: target,
            });
            Ok(Value::Null)
        }
        BridgeMethod::Mutate {
            statement,
            reason,
            preview,
            wait_secs,
        } => mutate(shared, scope, token, statement, reason, preview, wait_secs).await,
        BridgeMethod::Wait {
            approval_id,
            wait_secs,
        } => {
            match shared.approvals.get(&approval_id).await {
                Some(r) if r.request.agent_session_id == scope.agent_session_id => {}
                _ => return Err(MantaError::ApprovalNotFound(approval_id)),
            }
            let record = shared
                .approvals
                .wait_until_terminal(&approval_id, clamp_wait(shared, wait_secs))
                .await?;
            json(&MutateOutcome {
                approval_id: Some(approval_id),
                state: record.state,
            })
        }
    }
}

fn audit(shared: &Shared, scope: &SessionScope, statement: &str, outcome: String) {
    let _ = shared.events.send(UiEvent::AuditLogged {
        worktree: worktree(scope),
        agent_session_id: scope.agent_session_id.clone(),
        statement: statement.to_string(),
        outcome,
    });
}

async fn mutate(
    shared: &Arc<Shared>,
    scope: &SessionScope,
    token: &str,
    statement: String,
    reason: String,
    preview: Option<String>,
    wait_secs: Option<u64>,
) -> Result<Value> {
    // Fail fast, before touching the driver; the decision is taken on the live scope below.
    check_execution(
        scope.engine,
        scope.access_mode,
        ExecutionIntent::Mutate,
        &statement,
    )?;
    let driver = shared.drivers.driver(&scope.connection_id).await?;

    let preview = match preview {
        Some(query) => {
            check_execution(
                scope.engine,
                AccessMode::ReadOnly,
                ExecutionIntent::Read,
                &query,
            )?;
            let result = driver
                .execute_read(&scope.database, &query, Some(PREVIEW_LIMIT))
                .await?;
            Some(ApprovalPreview::new(query, result))
        }
        None => None,
    };

    // The connection may have been edited while we awaited the driver / preview.
    let live = shared
        .tokens
        .lookup(token)
        .ok_or_else(|| MantaError::Auth("session token revoked".into()))?;
    let scope = &live;
    let decision = check_execution(
        scope.engine,
        scope.access_mode,
        ExecutionIntent::Mutate,
        &statement,
    )?;

    match decision {
        PolicyDecision::AutoApprove(_) | PolicyDecision::Allow(_) => {
            // Detached so a client disconnect (which drops this future) neither cancels the
            // write mid-flight nor skips its audit line.
            let (shared, scope) = (shared.clone(), scope.clone());
            let write = tokio::spawn(async move {
                match driver.execute_write(&scope.database, &statement).await {
                    Ok(result) => {
                        audit(&shared, &scope, &statement, "executed".into());
                        ApprovalState::Executed { result }
                    }
                    Err(e) => {
                        audit(&shared, &scope, &statement, format!("failed: {e}"));
                        ApprovalState::Failed {
                            error: e.to_string(),
                        }
                    }
                }
            });
            let state = write
                .await
                .map_err(|e| MantaError::Driver(format!("write task failed: {e}")))?;
            json(&MutateOutcome {
                approval_id: None,
                state,
            })
        }
        PolicyDecision::NeedsApproval(classification) => {
            let mut request = ApprovalRequest::new(
                worktree(scope),
                scope.agent_session_id.clone(),
                scope.engine,
                scope.agent_name.clone(),
                statement,
                classification.kind,
                reason,
            );
            if let Some(p) = preview {
                request = request.with_preview(p);
            }
            let id = shared.approvals.submit(request).await;
            // The token may have been revoked while we awaited the driver / preview; in that case
            // `close_session` already ran and this fresh record would outlive its session.
            if shared.tokens.lookup(token).is_none() {
                shared
                    .approvals
                    .close_session(&scope.agent_session_id)
                    .await;
                return Err(MantaError::Auth("session token revoked".into()));
            }
            tokio::spawn(execute_when_approved(
                shared.clone(),
                scope.clone(),
                token.to_string(),
                id.clone(),
            ));
            let record = shared
                .approvals
                .wait_until_terminal(&id, clamp_wait(shared, wait_secs))
                .await?;
            json(&MutateOutcome {
                approval_id: Some(id),
                state: record.state,
            })
        }
    }
}

/// Runs the approved statement exactly once, independent of any client connection.
/// Driver and access mode are resolved at execution time, not at submit, so connection edits
/// made while the approval was pending apply.
async fn execute_when_approved(
    shared: Arc<Shared>,
    scope: SessionScope,
    token: String,
    id: String,
) {
    let Ok(ApprovalState::Executing { statement, .. }) =
        shared.approvals.wait_for_decision(&id).await
    else {
        return;
    };
    let outcome = async {
        let driver = shared.drivers.driver(&scope.connection_id).await?;
        // Re-check right before the write: a human-edited statement bypassed the submit-time
        // check, and the access mode may have been downgraded since. A stopped agent's session
        // is gone; its approved write still runs under the scope it was submitted with.
        let live = shared.tokens.lookup(&token);
        let access_mode = live.as_ref().unwrap_or(&scope).access_mode;
        check_execution(
            scope.engine,
            access_mode,
            ExecutionIntent::Mutate,
            &statement,
        )?;
        driver.execute_write(&scope.database, &statement).await
    }
    .await
    .map_err(|e| e.to_string());
    let label = match &outcome {
        Ok(_) => "executed".to_string(),
        Err(e) => format!("failed: {e}"),
    };
    match shared.approvals.complete(&id, outcome).await {
        Ok(_) => audit(&shared, &scope, &statement, label),
        Err(MantaError::ApprovalNotFound(_)) => audit(
            &shared,
            &scope,
            &statement,
            format!("{label} ({SESSION_CLOSED})"),
        ),
        Err(_) => {}
    }
}
