//! NDJSON wire protocol between the `manta` CLI and the in-app bridge.

use serde::{Deserialize, Serialize};

use crate::approval::ApprovalState;
use crate::connection::{AccessMode, EngineKind, EnvTag, WorktreeKey};
use crate::driver::QueryResult;

/// One request per line. `token` is the per-agent session token.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BridgeRequest {
    pub id: String,
    pub token: String,
    #[serde(flatten)]
    pub method: BridgeMethod,
}

/// Operation requested by the CLI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum BridgeMethod {
    Status,
    Schema {
        #[serde(default)]
        object: Option<String>,
    },
    Query {
        query: String,
        #[serde(default)]
        limit: Option<usize>,
        #[serde(default)]
        open_tab: bool,
    },
    Mutate {
        statement: String,
        reason: String,
        #[serde(default)]
        preview: Option<String>,
        #[serde(default)]
        wait_secs: Option<u64>,
    },
    Wait {
        approval_id: String,
        #[serde(default)]
        wait_secs: Option<u64>,
    },
    Open {
        target: String,
    },
}

/// Error body. Codes: `auth`, `query_rejected`, `session_switch_blocked`, `read_only_blocked`,
/// `approval_not_found`, `ssh_host_key_unknown`, `ssh_host_key_mismatch`, `driver`,
/// `bad_request`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BridgeError {
    pub code: String,
    pub message: String,
}

/// One response per line, echoing the request `id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BridgeResponse {
    pub id: String,
    pub ok: bool,
    pub data: Option<serde_json::Value>,
    pub error: Option<BridgeError>,
}

impl BridgeResponse {
    pub fn success(id: impl Into<String>, data: serde_json::Value) -> Self {
        Self {
            id: id.into(),
            ok: true,
            data: Some(data),
            error: None,
        }
    }

    pub fn failure(
        id: impl Into<String>,
        code: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            ok: false,
            data: None,
            error: Some(BridgeError {
                code: code.into(),
                message: message.into(),
            }),
        }
    }
}

/// Payload of a `status` response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusPayload {
    pub connection_name: String,
    pub engine: EngineKind,
    pub database: String,
    pub access_mode: AccessMode,
    pub env_tag: EnvTag,
}

/// Payload of a `mutate` / `wait` response. `approval_id` is `None` for auto-approved writes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MutateOutcome {
    pub approval_id: Option<String>,
    pub state: ApprovalState,
}

/// Events pushed to the UI. Approval cards use `ApprovalManager::subscribe()` instead.
#[derive(Debug, Clone, PartialEq)]
pub enum UiEvent {
    OpenObjectTab {
        worktree: WorktreeKey,
        object: String,
    },
    OpenQueryResultTab {
        worktree: WorktreeKey,
        title: String,
        result: QueryResult,
    },
    AuditLogged {
        worktree: WorktreeKey,
        agent_session_id: String,
        statement: String,
        outcome: String,
    },
}
