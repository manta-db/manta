//! Human-in-the-loop write approval state machine for guarded mutations.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, watch};
use uuid::Uuid;

use crate::classifier::StatementKind;
use crate::connection::{EngineKind, WorktreeKey};
use crate::driver::QueryResult;
use crate::{MantaError, Result};

const DEFAULT_EVENT_CHANNEL_CAPACITY: usize = 128;
/// Wait seconds assumed until an agent wait call reports its own.
const DEFAULT_WAIT_SECS: u32 = 90;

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
    pub agent_session_id: String,
    pub engine: EngineKind,
    pub agent_name: String,
    pub statement: String,
    pub statement_kind: StatementKind,
    pub reason: String,
    pub preview: Option<ApprovalPreview>,
    pub created_at_ms: u64,
    /// How long the current agent wait call blocks (the bridge's clamped wait seconds); set
    /// when an agent starts waiting on the record.
    pub wait_secs: u32,
}

impl ApprovalRequest {
    /// Creates a new pending approval request with a generated UUID identifier and timestamp.
    pub fn new(
        worktree: WorktreeKey,
        agent_session_id: impl Into<String>,
        engine: EngineKind,
        agent_name: impl Into<String>,
        statement: impl Into<String>,
        statement_kind: StatementKind,
        reason: impl Into<String>,
    ) -> Self {
        let created_at_ms = now_ms();
        Self {
            id: Uuid::new_v4().to_string(),
            worktree,
            agent_session_id: agent_session_id.into(),
            engine,
            agent_name: agent_name.into(),
            statement: statement.into(),
            statement_kind,
            reason: reason.into(),
            preview: None,
            created_at_ms,
            wait_secs: DEFAULT_WAIT_SECS,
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

/// Lifecycle state of a stored approval record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ApprovalState {
    Pending,
    Executing { statement: String, edited: bool },
    Executed { result: QueryResult },
    Failed { error: String },
    Rejected { note: Option<String> },
    Expired,
    Cancelled,
}

impl ApprovalState {
    /// True once no further transition is possible.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Executed { .. }
                | Self::Failed { .. }
                | Self::Rejected { .. }
                | Self::Expired
                | Self::Cancelled
        )
    }
}

/// Stored approval card: request, current state, expiry and number of agents waiting on it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApprovalRecord {
    pub request: ApprovalRequest,
    pub state: ApprovalState,
    pub expires_at_ms: u64,
    pub active_waiters: u32,
    /// When `active_waiters` last went from 0 to 1; `None` while nobody waits.
    pub waiting_since_ms: Option<u64>,
}

/// Live notification emitted whenever a record changes (state or waiter count).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ApprovalEvent {
    Changed(ApprovalRecord),
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

struct Entry {
    record: ApprovalRecord,
    tx: watch::Sender<ApprovalRecord>,
}

struct Inner {
    entries: Mutex<HashMap<String, Entry>>,
    events: broadcast::Sender<ApprovalEvent>,
    ttl: Duration,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Entry>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Publishes the entry's current record to watchers and UI subscribers (call under the lock).
    fn publish(&self, entry: &Entry) {
        entry.tx.send_replace(entry.record.clone());
        let _ = self
            .events
            .send(ApprovalEvent::Changed(entry.record.clone()));
    }
}

/// Decrements `active_waiters` when a `wait_until_terminal` future finishes or is dropped.
struct WaiterGuard {
    inner: Arc<Inner>,
    id: String,
}

impl Drop for WaiterGuard {
    fn drop(&mut self) {
        let mut map = self.inner.lock();
        if let Some(entry) = map.get_mut(&self.id) {
            entry.record.active_waiters = entry.record.active_waiters.saturating_sub(1);
            if entry.record.active_waiters == 0 {
                entry.record.waiting_since_ms = None;
            }
            self.inner.publish(entry);
        }
    }
}

/// Thread-safe store of approval records shared between bridge, executor and UI.
#[derive(Clone)]
pub struct ApprovalManager {
    inner: Arc<Inner>,
}

impl Default for ApprovalManager {
    fn default() -> Self {
        Self::new(Duration::from_secs(30 * 60))
    }
}

impl ApprovalManager {
    /// Creates a manager whose pending approvals expire after `ttl`.
    pub fn new(ttl: Duration) -> Self {
        let (events, _) = broadcast::channel(DEFAULT_EVENT_CHANNEL_CAPACITY);
        Self {
            inner: Arc::new(Inner {
                entries: Mutex::new(HashMap::new()),
                events,
                ttl,
            }),
        }
    }

    /// Subscribes to live `ApprovalEvent` notifications.
    pub fn subscribe(&self) -> broadcast::Receiver<ApprovalEvent> {
        self.inner.events.subscribe()
    }

    /// Stores `request` as a Pending record, starts its TTL timer and returns the id.
    pub async fn submit(&self, mut request: ApprovalRequest) -> String {
        let ttl = self.inner.ttl;
        let id = {
            let mut map = self.inner.lock();
            if request.id.is_empty() || map.contains_key(&request.id) {
                request.id = Uuid::new_v4().to_string();
            }
            let id = request.id.clone();
            let record = ApprovalRecord {
                request,
                state: ApprovalState::Pending,
                expires_at_ms: now_ms().saturating_add(ttl.as_millis() as u64),
                active_waiters: 0,
                waiting_since_ms: None,
            };
            let (tx, _) = watch::channel(record.clone());
            let entry = Entry { record, tx };
            self.inner.publish(&entry);
            map.insert(id.clone(), entry);
            id
        };

        let weak: Weak<Inner> = Arc::downgrade(&self.inner);
        let timer_id = id.clone();
        tokio::spawn(async move {
            tokio::time::sleep(ttl).await;
            if let Some(inner) = weak.upgrade() {
                let mut map = inner.lock();
                if let Some(entry) = map.get_mut(&timer_id)
                    && entry.record.state == ApprovalState::Pending
                {
                    entry.record.state = ApprovalState::Expired;
                    inner.publish(entry);
                }
            }
        });
        id
    }

    /// Returns a snapshot of the record, if it still exists.
    pub async fn get(&self, id: &str) -> Option<ApprovalRecord> {
        self.inner.lock().get(id).map(|e| e.record.clone())
    }

    fn subscribe_record(&self, id: &str) -> Result<watch::Receiver<ApprovalRecord>> {
        self.inner
            .lock()
            .get(id)
            .map(|e| e.tx.subscribe())
            .ok_or_else(|| MantaError::ApprovalNotFound(id.to_string()))
    }

    /// Waits until the state leaves `Pending` (executor use; not counted as a waiter).
    pub async fn wait_for_decision(&self, id: &str) -> Result<ApprovalState> {
        let mut rx = self.subscribe_record(id)?;
        let rec = rx
            .wait_for(|r| r.state != ApprovalState::Pending)
            .await
            .map_err(|_| MantaError::ApprovalNotFound(id.to_string()))?;
        Ok(rec.state.clone())
    }

    /// Waits up to `timeout` for a terminal state (CLI use). On timeout returns the current
    /// non-terminal record. Counts as an active waiter while the future is alive.
    pub async fn wait_until_terminal(&self, id: &str, timeout: Duration) -> Result<ApprovalRecord> {
        let (mut rx, _guard) = {
            let mut map = self.inner.lock();
            let entry = map
                .get_mut(id)
                .ok_or_else(|| MantaError::ApprovalNotFound(id.to_string()))?;
            entry.record.active_waiters += 1;
            if entry.record.active_waiters == 1 {
                entry.record.waiting_since_ms = Some(now_ms());
                entry.record.request.wait_secs =
                    u32::try_from(timeout.as_secs()).unwrap_or(u32::MAX);
            }
            self.inner.publish(entry);
            (
                entry.tx.subscribe(),
                WaiterGuard {
                    inner: self.inner.clone(),
                    id: id.to_string(),
                },
            )
        };
        let waited = tokio::time::timeout(timeout, rx.wait_for(|r| r.state.is_terminal()))
            .await
            .map(|res| res.map(|rec| rec.clone()));
        match waited {
            Ok(Ok(rec)) => Ok(rec),
            Ok(Err(_)) => Err(MantaError::ApprovalNotFound(id.to_string())),
            Err(_) => Ok(rx.borrow().clone()),
        }
    }

    /// Applies a user decision; only valid from `Pending`.
    pub async fn decide(&self, id: &str, decision: ApprovalDecision) -> Result<ApprovalRecord> {
        let mut map = self.inner.lock();
        let entry = map
            .get_mut(id)
            .ok_or_else(|| MantaError::ApprovalNotFound(id.to_string()))?;
        if entry.record.state != ApprovalState::Pending {
            return Err(MantaError::ApprovalNotPending(id.to_string()));
        }
        entry.record.state = match decision {
            ApprovalDecision::Approve => ApprovalState::Executing {
                statement: entry.record.request.statement.clone(),
                edited: false,
            },
            ApprovalDecision::EditAndApprove { statement } => ApprovalState::Executing {
                statement,
                edited: true,
            },
            ApprovalDecision::Reject { note } => ApprovalState::Rejected { note },
        };
        self.inner.publish(entry);
        Ok(entry.record.clone())
    }

    /// Records the execution outcome; only valid from `Executing`.
    pub async fn complete(
        &self,
        id: &str,
        outcome: std::result::Result<QueryResult, String>,
    ) -> Result<ApprovalRecord> {
        let mut map = self.inner.lock();
        let entry = map
            .get_mut(id)
            .ok_or_else(|| MantaError::ApprovalNotFound(id.to_string()))?;
        if !matches!(entry.record.state, ApprovalState::Executing { .. }) {
            return Err(MantaError::ApprovalNotPending(id.to_string()));
        }
        entry.record.state = match outcome {
            Ok(result) => ApprovalState::Executed { result },
            Err(error) => ApprovalState::Failed { error },
        };
        self.inner.publish(entry);
        Ok(entry.record.clone())
    }

    /// Cancels pending approvals of `agent_session_id`, then forgets all its records.
    /// Returns the number of approvals cancelled.
    pub async fn close_session(&self, agent_session_id: &str) -> usize {
        let mut map = self.inner.lock();
        let mut cancelled = 0;
        for entry in map
            .values_mut()
            .filter(|e| e.record.request.agent_session_id == agent_session_id)
        {
            if entry.record.state == ApprovalState::Pending {
                entry.record.state = ApprovalState::Cancelled;
                self.inner.publish(entry);
                cancelled += 1;
            }
        }
        map.retain(|_, e| e.record.request.agent_session_id != agent_session_id);
        cancelled
    }

    /// Rejects every pending approval on `connection_id` with `note`; executing and finished
    /// records are left alone. Returns the number rejected.
    pub async fn reject_pending_for_connection(&self, connection_id: &str, note: &str) -> usize {
        let mut map = self.inner.lock();
        let mut rejected = 0;
        for entry in map.values_mut().filter(|e| {
            e.record.state == ApprovalState::Pending
                && e.record.request.worktree.connection_id == connection_id
        }) {
            entry.record.state = ApprovalState::Rejected {
                note: Some(note.to_string()),
            };
            self.inner.publish(entry);
            rejected += 1;
        }
        rejected
    }

    /// Rejects every pending approval on `connection_id` belonging to `agent_session_id`, leaving
    /// other agent sessions (such as in-app agent tabs) and executing/finished records untouched.
    pub async fn reject_pending_for_connection_session(
        &self,
        connection_id: &str,
        agent_session_id: &str,
        note: &str,
    ) -> usize {
        let mut map = self.inner.lock();
        let mut rejected = 0;
        for entry in map.values_mut().filter(|e| {
            e.record.state == ApprovalState::Pending
                && e.record.request.worktree.connection_id == connection_id
                && e.record.request.agent_session_id == agent_session_id
        }) {
            entry.record.state = ApprovalState::Rejected {
                note: Some(note.to_string()),
            };
            self.inner.publish(entry);
            rejected += 1;
        }
        rejected
    }

    fn collect(&self, keep: impl Fn(&ApprovalRecord) -> bool) -> Vec<ApprovalRecord> {
        let mut items: Vec<ApprovalRecord> = self
            .inner
            .lock()
            .values()
            .filter(|e| keep(&e.record))
            .map(|e| e.record.clone())
            .collect();
        items.sort_by(|a, b| {
            a.request
                .created_at_ms
                .cmp(&b.request.created_at_ms)
                .then_with(|| a.request.id.cmp(&b.request.id))
        });
        items
    }

    /// Pending records for `worktree`, oldest first.
    pub async fn pending_for_worktree(&self, worktree: &WorktreeKey) -> Vec<ApprovalRecord> {
        self.collect(|r| r.state == ApprovalState::Pending && &r.request.worktree == worktree)
    }

    /// All pending records, oldest first.
    pub async fn all_pending(&self) -> Vec<ApprovalRecord> {
        self.collect(|r| r.state == ApprovalState::Pending)
    }

    /// All records (any state) belonging to `agent_session_id`, oldest first.
    pub async fn records_for_session(&self, agent_session_id: &str) -> Vec<ApprovalRecord> {
        self.collect(|r| r.request.agent_session_id == agent_session_id)
    }
}
