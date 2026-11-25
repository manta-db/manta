//! Human-in-the-loop write approval state machine for guarded mutations.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, broadcast, oneshot};
use uuid::Uuid;

use crate::classifier::StatementKind;
use crate::connection::{EngineKind, WorktreeKey};
use crate::driver::QueryResult;
use crate::{MantaError, Result};

const DEFAULT_EVENT_CHANNEL_CAPACITY: usize = 128;

/// Optional read-only `--preview` query and its captured result attached to an approval card.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApprovalPreview {
    pub query: String,
    pub result: QueryResult,
}

impl ApprovalPreview {
    /// Wraps a read-only preview query and the driver result produced for UI review.
    pub fn new(query: impl Into<String>, result: QueryResult) -> Self {
        Self {
            query: query.into(),
            result,
        }
    }
}

/// Pending write/DDL approval request scoped to a `(connection_id, database)` worktree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub id: String,
    pub worktree: WorktreeKey,
    pub engine: EngineKind,
    pub agent_name: String,
    pub statement: String,
    pub statement_kind: StatementKind,
    pub reason: String,
    pub preview: Option<ApprovalPreview>,
    pub created_at_ms: u64,
}

impl ApprovalRequest {
    /// Creates a new pending approval request with a generated UUID identifier and timestamp.
    pub fn new(
        worktree: WorktreeKey,
        engine: EngineKind,
        agent_name: impl Into<String>,
        statement: impl Into<String>,
        statement_kind: StatementKind,
        reason: impl Into<String>,
    ) -> Self {
        let created_at_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        Self {
            id: Uuid::new_v4().to_string(),
            worktree,
            engine,
            agent_name: agent_name.into(),
            statement: statement.into(),
            statement_kind,
            reason: reason.into(),
            preview: None,
            created_at_ms,
        }
    }

    /// Attaches an optional `--preview` query result to this approval request.
    pub fn with_preview(mut self, preview: ApprovalPreview) -> Self {
        self.preview = Some(preview);
        self
    }
}

/// User decision submitted from the UI Approval Drawer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApprovalDecision {
    /// Run the submitted statement verbatim.
    Approve,
    /// Run a user-edited replacement statement instead of the original one.
    EditAndApprove { statement: String },
    /// Reject the mutation with an optional explanation returned to the agent.
    Reject { note: Option<String> },
}

/// Terminal resolution outcome delivered to the waiting caller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApprovalStatus {
    Approved,
    EditedAndApproved { statement: String },
    Rejected { note: Option<String> },
    TimedOut,
    Cancelled,
}

/// Live notification emitted whenever an approval request is queued or resolved.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ApprovalEvent {
    Requested(ApprovalRequest),
    Resolved {
        request_id: String,
        worktree: WorktreeKey,
        status: ApprovalStatus,
    },
}

struct PendingEntry {
    request: ApprovalRequest,
    sender: oneshot::Sender<ApprovalStatus>,
}

struct ApprovalManagerInner {
    pending: Mutex<HashMap<String, PendingEntry>>,
    events: broadcast::Sender<ApprovalEvent>,
}

/// Thread-safe async state machine coordinating pending mutation approvals between bridge and UI.
#[derive(Clone)]
pub struct ApprovalManager {
    inner: Arc<ApprovalManagerInner>,
}

impl Default for ApprovalManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ApprovalManager {
    /// Creates an `ApprovalManager` with a default broadcast buffer for UI observers.
    pub fn new() -> Self {
        let (events, _) = broadcast::channel(DEFAULT_EVENT_CHANNEL_CAPACITY);
        Self {
            inner: Arc::new(ApprovalManagerInner {
                pending: Mutex::new(HashMap::new()),
                events,
            }),
        }
    }

    /// Subscribes to live `ApprovalEvent` notifications for UI drawers and worktree badges.
    pub fn subscribe(&self) -> broadcast::Receiver<ApprovalEvent> {
        self.inner.events.subscribe()
    }

    /// Enqueues `request` and returns `(request_id, receiver)` for awaiting a user decision.
    pub async fn submit(
        &self,
        mut request: ApprovalRequest,
    ) -> (String, oneshot::Receiver<ApprovalStatus>) {
        let (sender, receiver) = oneshot::channel();
        let mut guard = self.inner.pending.lock().await;
        if request.id.is_empty() || guard.contains_key(&request.id) {
            request.id = Uuid::new_v4().to_string();
        }
        let id = request.id.clone();
        guard.insert(
            id.clone(),
            PendingEntry {
                request: request.clone(),
                sender,
            },
        );
        drop(guard);

        let _ = self.inner.events.send(ApprovalEvent::Requested(request));
        (id, receiver)
    }

    /// Waits up to `timeout` for a decision on `id`, cleaning up the pending entry if it expires.
    pub async fn wait_for_decision(
        &self,
        id: &str,
        mut receiver: oneshot::Receiver<ApprovalStatus>,
        timeout: Duration,
    ) -> ApprovalStatus {
        match tokio::time::timeout(timeout, &mut receiver).await {
            Ok(Ok(status)) => status,
            Ok(Err(_)) => {
                // Sender was dropped without sending; ensure stale map entry does not linger.
                if let Some(entry) = self.take_pending(id).await {
                    self.emit_resolved(id, entry.request.worktree, ApprovalStatus::Cancelled);
                }
                ApprovalStatus::Cancelled
            }
            Err(_) => match self.take_pending(id).await {
                Some(entry) => {
                    self.emit_resolved(id, entry.request.worktree, ApprovalStatus::TimedOut);
                    ApprovalStatus::TimedOut
                }
                None => {
                    // A concurrent `decide` or `cancel` removed the entry right before we locked.
                    receiver.try_recv().unwrap_or(ApprovalStatus::Cancelled)
                }
            },
        }
    }

    /// Resolves a pending request with `decision`, notifying both the waiter and UI observers.
    pub async fn decide(&self, id: &str, decision: ApprovalDecision) -> Result<ApprovalStatus> {
        let entry = self.take_pending(id).await.ok_or_else(|| {
            MantaError::ApprovalTimedOut(format!("approval request '{id}' is no longer pending"))
        })?;

        let status = match decision {
            ApprovalDecision::Approve => ApprovalStatus::Approved,
            ApprovalDecision::EditAndApprove { statement } => {
                ApprovalStatus::EditedAndApproved { statement }
            }
            ApprovalDecision::Reject { note } => ApprovalStatus::Rejected { note },
        };

        let _ = entry.sender.send(status.clone());
        self.emit_resolved(id, entry.request.worktree, status.clone());

        Ok(status)
    }

    /// Cancels and removes a pending request (for example when a CLI client disconnects).
    pub async fn cancel(&self, id: &str) -> bool {
        let Some(entry) = self.take_pending(id).await else {
            return false;
        };

        let _ = entry.sender.send(ApprovalStatus::Cancelled);
        self.emit_resolved(id, entry.request.worktree, ApprovalStatus::Cancelled);
        true
    }

    async fn take_pending(&self, id: &str) -> Option<PendingEntry> {
        let mut guard = self.inner.pending.lock().await;
        guard.remove(id)
    }

    fn emit_resolved(&self, request_id: &str, worktree: WorktreeKey, status: ApprovalStatus) {
        let _ = self.inner.events.send(ApprovalEvent::Resolved {
            request_id: request_id.to_string(),
            worktree,
            status,
        });
    }

    /// Returns all currently pending approval requests belonging to `worktree`.
    pub async fn pending_for_worktree(&self, worktree: &WorktreeKey) -> Vec<ApprovalRequest> {
        let guard = self.inner.pending.lock().await;
        let mut items: Vec<ApprovalRequest> = guard
            .values()
            .filter(|entry| &entry.request.worktree == worktree)
            .map(|entry| entry.request.clone())
            .collect();
        sort_requests(&mut items);
        items
    }

    /// Returns all currently pending approval requests across all worktrees.
    pub async fn all_pending(&self) -> Vec<ApprovalRequest> {
        let guard = self.inner.pending.lock().await;
        let mut items: Vec<ApprovalRequest> =
            guard.values().map(|entry| entry.request.clone()).collect();
        sort_requests(&mut items);
        items
    }
}

fn sort_requests(items: &mut [ApprovalRequest]) {
    items.sort_by(|a, b| {
        a.created_at_ms
            .cmp(&b.created_at_ms)
            .then_with(|| a.id.cmp(&b.id))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancel_resolves_active_receiver_as_cancelled_and_isolates_worktrees() {
        let manager = ApprovalManager::new();
        let wt1 = WorktreeKey::new("c1", "db1");
        let wt2 = WorktreeKey::new("c1", "db2");

        let req1 = ApprovalRequest::new(
            wt1.clone(),
            EngineKind::Sqlite,
            "claude",
            "DELETE FROM a",
            StatementKind::Write,
            "cleanup",
        );
        let req2 = ApprovalRequest::new(
            wt2.clone(),
            EngineKind::Sqlite,
            "codex",
            "DELETE FROM b",
            StatementKind::Write,
            "cleanup",
        );

        let (id1, rx1) = manager.submit(req1).await;
        let (id2, rx2) = manager.submit(req2).await;

        assert_eq!(manager.pending_for_worktree(&wt1).await.len(), 1);
        assert_eq!(manager.pending_for_worktree(&wt2).await.len(), 1);
        assert_eq!(manager.all_pending().await.len(), 2);

        assert!(manager.cancel(&id1).await);
        assert_eq!(
            manager
                .wait_for_decision(&id1, rx1, Duration::from_secs(1))
                .await,
            ApprovalStatus::Cancelled
        );
        assert!(manager.pending_for_worktree(&wt1).await.is_empty());
        assert_eq!(manager.pending_for_worktree(&wt2).await.len(), 1);

        manager
            .decide(&id2, ApprovalDecision::Approve)
            .await
            .unwrap();
        assert_eq!(rx2.await.unwrap(), ApprovalStatus::Approved);
        assert!(manager.all_pending().await.is_empty());
    }
}
