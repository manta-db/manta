//! NDJSON wire protocol between the `manta` CLI and the in-app bridge.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::approval::ApprovalState;
use crate::connection::{AccessMode, EngineKind, EnvTag, WorktreeKey};
use crate::driver::QueryResult;

/// Maps any filesystem socket path to a deterministic Windows Named Pipe name
/// (`\\.\pipe\manta-bridge-<16-hex>`), preserving paths that already start with `\\.\pipe\`.
pub fn windows_pipe_name_for_path(socket_path: &Path) -> String {
    let raw = socket_path.to_string_lossy();
    let lower_prefix = raw.get(..9).map(|p| p.eq_ignore_ascii_case(r"\\.\pipe\"));
    if lower_prefix == Some(true) {
        return raw.into_owned();
    }
    let normalized = raw.replace('/', "\\").to_ascii_lowercase();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in normalized.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!(r"\\.\pipe\manta-bridge-{hash:016x}")
}

/// Resolves the platform-native local IPC endpoint string for `socket_path`.
///
/// - Unix: returns `socket_path` as-is (Unix domain socket path).
/// - Windows: returns `windows_pipe_name_for_path(socket_path)` (Named Pipe path).
pub fn resolve_bridge_endpoint(socket_path: &Path) -> String {
    #[cfg(windows)]
    {
        windows_pipe_name_for_path(socket_path)
    }
    #[cfg(not(windows))]
    {
        socket_path.to_string_lossy().into_owned()
    }
}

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
    AgentStatus {
        status: ReportedStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_session_id: Option<String>,
    },
    /// A second app launch handing its arguments (file path or `manta://` link) to the running
    /// window. Needs no token: the endpoint only accepts the owning user, who could run the app
    /// with these arguments anyway.
    Launch {
        #[serde(default)]
        args: Vec<String>,
    },
}

/// Status an agent hook reports about itself.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ReportedStatus {
    Working,
    NeedsYou,
    Idle,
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
    #[serde(default)]
    pub cross_connection: bool,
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
        agent_session_id: Option<String>,
    },
    OpenQueryResultTab {
        worktree: WorktreeKey,
        title: String,
        result: QueryResult,
        agent_session_id: Option<String>,
    },
    AuditLogged {
        worktree: WorktreeKey,
        agent_session_id: String,
        statement: String,
        outcome: String,
    },
    AgentStatus {
        worktree: WorktreeKey,
        agent_session_id: String,
        status: ReportedStatus,
        provider_session_id: Option<String>,
    },
    /// Arguments of a second app launch, for the running window to open.
    Launch { args: Vec<String> },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_payload_cross_connection_defaults_false() {
        let v = serde_json::json!({"connection_name":"c","engine":"Postgres","database":"d",
            "access_mode":"ReadOnly","env_tag":"Local"});
        let s: StatusPayload = serde_json::from_value(v).unwrap();
        assert!(!s.cross_connection);
    }

    #[test]
    fn agent_status_round_trips() {
        let json = r#"{"method":"agent_status","params":{"status":"needs-you"}}"#;
        let m: BridgeMethod = serde_json::from_str(json).unwrap();
        assert_eq!(
            m,
            BridgeMethod::AgentStatus {
                status: ReportedStatus::NeedsYou,
                provider_session_id: None,
            }
        );
        let back: serde_json::Value = serde_json::to_value(&m).unwrap();
        assert_eq!(
            back,
            serde_json::from_str::<serde_json::Value>(json).unwrap()
        );
    }

    #[test]
    fn agent_status_carries_provider_session_id() {
        let json = r#"{"method":"agent_status","params":{"status":"idle","provider_session_id":"abc"}}"#;
        let m: BridgeMethod = serde_json::from_str(json).unwrap();
        assert_eq!(
            m,
            BridgeMethod::AgentStatus {
                status: ReportedStatus::Idle,
                provider_session_id: Some("abc".into()),
            }
        );
        let back: serde_json::Value = serde_json::to_value(&m).unwrap();
        assert_eq!(
            back,
            serde_json::from_str::<serde_json::Value>(json).unwrap()
        );
    }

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

    #[test]
    fn windows_pipe_name_is_deterministic_case_insensitive_and_preserves_raw_pipe_paths() {
        let a = windows_pipe_name_for_path(std::path::Path::new(
            r"C:\Users\Alice\AppData\Roaming\manta\run\bridge.sock",
        ));
        let b = windows_pipe_name_for_path(std::path::Path::new(
            r"c:\users\alice\appdata\roaming\manta\run\bridge.sock",
        ));
        assert_eq!(a, b);
        let hex = a
            .strip_prefix(r"\\.\pipe\manta-bridge-")
            .expect("pipe prefix");
        assert_eq!(hex.len(), 16);
        assert!(hex.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(
            windows_pipe_name_for_path(std::path::Path::new(r"\\.\pipe\custom-pipe")),
            r"\\.\pipe\custom-pipe"
        );
    }
}
