//! NDJSON wire protocol between the `manta` CLI and the in-app bridge.

use serde::{Deserialize, Serialize};

use crate::approval::ApprovalState;
use crate::connection::{AccessMode, EngineKind, EnvTag, WorktreeKey};
use crate::driver::QueryResult;

/// One request per line. `token` is the per-agent session token or workspace MCP token.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BridgeRequest {
    pub id: String,
    pub token: String,
    /// Optional client display name (e.g. from MCP `initialize.params.clientInfo.name`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_name: Option<String>,
    #[serde(flatten)]
    pub method: BridgeMethod,
}

/// Operation requested by the CLI or MCP server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum BridgeMethod {
    Capabilities,
    Status,
    ListConnections,
    ListDatabases {
        connection: String,
    },
    Schema {
        #[serde(default)]
        object: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        connection: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        database: Option<String>,
    },
    Query {
        query: String,
        #[serde(default)]
        limit: Option<usize>,
        #[serde(default)]
        open_tab: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        connection: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        database: Option<String>,
    },
    Mutate {
        statement: String,
        reason: String,
        #[serde(default)]
        preview: Option<String>,
        #[serde(default)]
        wait_secs: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        connection: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        database: Option<String>,
    },
    Wait {
        approval_id: String,
        #[serde(default)]
        wait_secs: Option<u64>,
    },
    Open {
        target: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        connection: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        database: Option<String>,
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

/// Public, secret-free metadata of one connection exposed to workspace MCP clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceConnectionInfo {
    pub id: String,
    pub name: String,
    pub engine: EngineKind,
    pub env_tag: EnvTag,
    pub access_mode: AccessMode,
    pub default_database: Option<String>,
    #[serde(default = "crate::connection::default_agent_query_timeout_secs")]
    pub agent_query_timeout_secs: u32,
}

/// Payload of a `capabilities` response describing the authenticated token's scope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum BridgeCapabilities {
    Worktree(StatusPayload),
    Workspace {
        connections: Vec<WorkspaceConnectionInfo>,
    },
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_bridge_request_deserializes_without_new_optional_fields() {
        let legacy = r#"{"id":"1","token":"tok","method":"query","params":{"query":"SELECT 1"}}"#;
        let req: BridgeRequest = serde_json::from_str(legacy).unwrap();
        assert_eq!(req.client_name, None);
        assert_eq!(
            req.method,
            BridgeMethod::Query {
                query: "SELECT 1".into(),
                limit: None,
                open_tab: false,
                connection: None,
                database: None,
            }
        );
    }

    #[test]
    fn workspace_capabilities_and_list_connections_round_trip() {
        let caps = BridgeCapabilities::Workspace {
            connections: vec![WorkspaceConnectionInfo {
                id: "c1".into(),
                name: "Local PG".into(),
                engine: EngineKind::Postgres,
                env_tag: EnvTag::Local,
                access_mode: AccessMode::ApprovalRequired,
                default_database: Some("app".into()),
                agent_query_timeout_secs: 30,
            }],
        };
        let raw = serde_json::to_string(&caps).unwrap();
        assert!(raw.contains("\"mode\":\"workspace\""), "{raw}");
        let back: BridgeCapabilities = serde_json::from_str(&raw).unwrap();
        assert_eq!(back, caps);
    }

    #[test]
    fn workspace_info_without_timeout_field_loads_default() {
        let raw = r#"{"id":"c1","name":"pg","engine":"Postgres","env_tag":"Local","access_mode":"ApprovalRequired","default_database":null}"#;
        let info: WorkspaceConnectionInfo = serde_json::from_str(raw).unwrap();
        assert_eq!(info.agent_query_timeout_secs, 30);
    }
}
