use std::collections::HashMap;
use std::io::{BufRead, BufReader, Cursor, Write};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use manta_bridge::{BridgeConfig, BridgeServer, SessionScope, generate_token};
use manta_cli::mcp::{
    McpConfig, default_socket_path, parse_mcp_args, percent_decode_segment, percent_encode_segment,
    serve_mcp,
};
use manta_core::approval::{ApprovalDecision, ApprovalManager};
use manta_core::connection::{AccessMode, EngineKind, EnvTag};
use manta_core::driver::{
    CellEdit, ColumnInfo, DriverAdapter, DriverCapabilities, DriverProvider, ObjectSchema,
    PageRequest, QueryResult, SchemaSummary, Value as DbValue,
};
use manta_core::ipc::WorkspaceConnectionInfo;
use manta_core::Result;
use serde_json::{Value, json};

struct MockDriver;

#[async_trait]
impl DriverAdapter for MockDriver {
    fn engine(&self) -> EngineKind {
        EngineKind::Postgres
    }
    fn capabilities(&self) -> DriverCapabilities {
        DriverCapabilities::default()
    }
    async fn list_databases(&self) -> Result<Vec<String>> {
        Ok(vec!["app".into(), "sales/2026".into()])
    }
    async fn get_schema(&self, database: &str, _object: Option<&str>) -> Result<SchemaSummary> {
        Ok(SchemaSummary {
            database: database.to_string(),
            objects: vec![ObjectSchema {
                name: "users".into(),
                schema: Some("public".into()),
                kind: "table".into(),
                columns: vec![ColumnInfo {
                    name: "id".into(),
                    data_type: "bigint".into(),
                    nullable: false,
                    is_primary_key: true,
                    default_value: None,
                    is_auto_generated: true,
                    origin: None,
                    is_generated: false,
                    on_update_expr: None,
                    enum_values: Vec::new(),
                }],
                indexes: vec![],
                foreign_keys: vec![],
            }],
        })
    }
    async fn fetch_page(&self, _d: &str, _r: PageRequest) -> Result<QueryResult> {
        Ok(QueryResult::default())
    }
    async fn execute_read(&self, _d: &str, _q: &str, _l: Option<usize>) -> Result<QueryResult> {
        Ok(QueryResult {
            columns: vec![ColumnInfo {
                name: "n".into(),
                data_type: "int".into(),
                nullable: false,
                is_primary_key: false,
                default_value: None,
                is_auto_generated: false,
                origin: None,
                is_generated: false,
                on_update_expr: None,
                enum_values: Vec::new(),
            }],
            rows: vec![vec![DbValue::Int(42)]],
            rows_affected: 0,
            execution_time_ms: 3,
            truncated: false,
            total_count: None,
            row_ids: Vec::new(),
        })
    }
    async fn execute_write(&self, _d: &str, _s: &str) -> Result<QueryResult> {
        Ok(QueryResult {
            rows_affected: 2,
            execution_time_ms: 5,
            ..Default::default()
        })
    }
    async fn apply_edits(&self, _d: &str, _t: &str, _e: &[CellEdit]) -> Result<u64> {
        Ok(0)
    }
    async fn close(&self) -> Result<()> {
        Ok(())
    }
}

struct MockProvider;

#[async_trait]
impl DriverProvider for MockProvider {
    async fn driver(&self, _id: &str) -> Result<Arc<dyn DriverAdapter>> {
        Ok(Arc::new(MockDriver))
    }
}

fn run_lines(cfg: McpConfig, input_lines: &[Value]) -> Vec<Value> {
    let mut input = String::new();
    for line in input_lines {
        input.push_str(&serde_json::to_string(line).unwrap());
        input.push('\n');
    }
    run_raw(cfg, &input)
}

fn run_raw(cfg: McpConfig, raw_input: &str) -> Vec<Value> {
    let mut out = Vec::<u8>::new();
    // Wrap Vec in a Write adapter so we can inspect it after serve_mcp returns.
    struct SharedBuf(Arc<std::sync::Mutex<Vec<u8>>>);
    impl Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let shared = Arc::new(std::sync::Mutex::new(Vec::new()));
    serve_mcp(
        Cursor::new(raw_input.as_bytes()),
        SharedBuf(shared.clone()),
        cfg,
    )
    .unwrap();
    out.extend_from_slice(&shared.lock().unwrap());
    String::from_utf8(out)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).expect("stdout must be valid JSON-RPC lines"))
        .collect()
}

fn by_id<'a>(responses: &'a [Value], id: &Value) -> &'a Value {
    responses
        .iter()
        .find(|r| r.get("id") == Some(id))
        .unwrap_or_else(|| panic!("no response with id={id} in {responses:?}"))
}

#[test]
fn socket_path_and_percent_encoding_helpers() {
    let mut env = HashMap::new();
    #[cfg(unix)]
    {
        env.insert("XDG_RUNTIME_DIR".into(), "/run/user/1000".into());
        assert_eq!(
            default_socket_path(&env).as_deref(),
            Some("/run/user/1000/manta/bridge.sock")
        );
        env.insert("XDG_RUNTIME_DIR".into(), "".into());
        env.insert("HOME".into(), "/home/tester".into());
        let fallback = default_socket_path(&env).unwrap();
        assert!(fallback.ends_with("/manta/run/bridge.sock"), "{fallback}");
    }
    #[cfg(windows)]
    {
        env.insert("APPDATA".into(), r"C:\Users\Tester\AppData\Roaming".into());
        let pipe = default_socket_path(&env).unwrap();
        assert!(pipe.starts_with(r"\\.\pipe\manta-bridge-"), "{pipe}");
    }

    // parse_mcp_args requires token
    assert!(parse_mcp_args(&[], &env).is_err());
    env.insert("MANTA_TOKEN".into(), "tok123".into());
    let cfg = parse_mcp_args(&[], &env).unwrap();
    assert_eq!(cfg.token, "tok123");
    assert_eq!(cfg.default_wait_secs, 30);

    let enc = percent_encode_segment("sales/2026 #1%");
    assert!(!enc.contains('/'));
    assert!(!enc.contains(' '));
    assert_eq!(percent_decode_segment(&enc).unwrap(), "sales/2026 #1%");
}

#[tokio::test]
async fn mcp_workspace_protocol_tools_resources_and_jsonrpc_errors() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("bridge.sock");
    let approvals = ApprovalManager::new(Duration::from_secs(60));
    let (handle, _events) = BridgeServer::start(
        BridgeConfig::new(&sock),
        Arc::new(MockProvider),
        approvals.clone(),
    )
    .await
    .unwrap();

    let token = generate_token();
    handle.set_workspace_connections(vec![WorkspaceConnectionInfo {
        id: "conn-1".into(),
        name: "My App / Prod".into(),
        engine: EngineKind::Postgres,
        env_tag: EnvTag::Local,
        access_mode: AccessMode::ApprovalRequired,
        default_database: Some("sales/2026".into()),
        agent_query_timeout_secs: 30,
    }]);
    handle.set_mcp_config(true, Some(token.clone()), Default::default());

    let handle_token_for_newer_test = token.clone();
    let cfg = McpConfig {
        socket: sock.to_string_lossy().into_owned(),
        token,
        default_wait_secs: 1,
    };

    // Exercise protocol edge cases, tools/list, tools/call, and percent-encoded resources.
    let raw = [
        "{not valid json".to_string(),
        json!({"jsonrpc":"2.0","id":null,"method":"ping"}).to_string(),
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","clientInfo":{"name":"Cursor"}}}).to_string(),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}).to_string(),
        json!({"jsonrpc":"2.0","id":"two","method":"ping"}).to_string(),
        json!({"jsonrpc":"2.0","id":3,"method":"unknown/method"}).to_string(),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/list"}).to_string(),
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"list_connections","arguments":{}}}).to_string(),
        json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"query","arguments":{"connection":"conn-1","sql":"SELECT 42"}}}).to_string(),
        json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"query","arguments":{"connection":"conn-1","sql":"DELETE FROM users"}}}).to_string(),
        json!({"jsonrpc":"2.0","id":8,"method":"resources/list"}).to_string(),
        json!({"jsonrpc":"2.0","id":9,"method":"resources/templates/list"}).to_string(),
        json!({"jsonrpc":"2.0","id":10,"method":"resources/read","params":{"uri":"manta://connection/conn-1/sales%2F2026/schema"}}).to_string(),
        json!({"jsonrpc":"2.0","id":11,"method":"resources/read","params":{"uri":"manta://unknown"}}).to_string(),
        json!({"jsonrpc":"2.0","id":12,"method":"resources/read","params":{"uri":"manta://connection/conn-1//schema"}}).to_string(),
    ]
    .join("\n")
        + "\n";

    let responses = tokio::task::spawn_blocking(move || run_raw(cfg, &raw))
        .await
        .unwrap();

    // Parse error (-32700) and id:null (-32600) both emitted; notification emitted NOTHING.
    assert!(responses.iter().any(|r| r["error"]["code"] == -32700));
    assert!(responses.iter().any(|r| r["error"]["code"] == -32600));
    assert_eq!(responses.len(), 14, "{responses:?}");

    // Initialize negotiated 2025-03-26.
    let init = by_id(&responses, &json!(1));
    assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(init["result"]["serverInfo"]["name"], "manta");

    // Newer MCP protocol versions (e.g. Codex 2025-06-18) negotiate 2025-03-26 and keep annotations.
    let newer_cfg = McpConfig {
        socket: sock.to_string_lossy().into_owned(),
        token: handle_token_for_newer_test.clone(),
        default_wait_secs: 1,
    };
    let newer_responses = tokio::task::spawn_blocking(move || {
        run_lines(
            newer_cfg,
            &[
                json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","clientInfo":{"name":"Codex"}}}),
                json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
            ],
        )
    })
    .await
    .unwrap();
    assert_eq!(
        by_id(&newer_responses, &json!(1))["result"]["protocolVersion"],
        "2025-03-26"
    );
    let newer_tools = by_id(&newer_responses, &json!(2))["result"]["tools"]
        .as_array()
        .unwrap();
    assert!(
        newer_tools[0].get("annotations").is_some(),
        "2025-06-18 clients must receive tool annotations"
    );

    // String id echoed verbatim on ping.
    assert_eq!(by_id(&responses, &json!("two"))["result"], json!({}));

    // Unknown method -> -32601.
    assert_eq!(by_id(&responses, &json!(3))["error"]["code"], -32601);

    // tools/list returns 7 workspace tools with 2025 annotations.
    let tools = by_id(&responses, &json!(4))["result"]["tools"]
        .as_array()
        .unwrap();
    assert_eq!(tools.len(), 7);
    assert!(tools[0].get("annotations").is_some());

    // query read succeeds with rows; write via query returns tool isError:true.
    let q_ok = &by_id(&responses, &json!(6))["result"];
    assert_eq!(q_ok["isError"], false);
    assert!(q_ok["content"][0]["text"].as_str().unwrap().contains("42"));

    let q_write = &by_id(&responses, &json!(7))["result"];
    assert_eq!(q_write["isError"], true);

    // resources/list percent-encodes `sales/2026` as `sales%2F2026`.
    let res_list = by_id(&responses, &json!(8))["result"]["resources"]
        .as_array()
        .unwrap();
    assert!(res_list
        .iter()
        .any(|r| r["uri"] == "manta://connection/conn-1/sales%2F2026/schema"));

    // resources/templates/list advertises the schema template.
    let templates = by_id(&responses, &json!(9))["result"]["resourceTemplates"]
        .as_array()
        .unwrap();
    assert_eq!(templates.len(), 1);

    // resources/read decodes `sales%2F2026` and returns schema JSON.
    let schema_res = &by_id(&responses, &json!(10))["result"]["contents"][0];
    assert_eq!(schema_res["mimeType"], "application/json");
    assert!(schema_res["text"].as_str().unwrap().contains("users"));

    // Unknown resource or empty database segment returns -32002.
    assert_eq!(by_id(&responses, &json!(11))["error"]["code"], -32002);
    assert_eq!(by_id(&responses, &json!(12))["error"]["code"], -32002);

    handle.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_mutate_approval_wait_and_concurrent_ping_plus_worktree_mode() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("bridge.sock");
    let approvals = ApprovalManager::new(Duration::from_secs(60));
    let (handle, _events) = BridgeServer::start(
        BridgeConfig::new(&sock),
        Arc::new(MockProvider),
        approvals.clone(),
    )
    .await
    .unwrap();

    let ws_token = generate_token();
    handle.set_workspace_connections(vec![WorkspaceConnectionInfo {
        id: "c1".into(),
        name: "Local".into(),
        engine: EngineKind::Postgres,
        env_tag: EnvTag::Local,
        access_mode: AccessMode::ApprovalRequired,
        default_database: Some("app".into()),
        agent_query_timeout_secs: 30,
    }]);
    handle.set_mcp_config(true, Some(ws_token.clone()), Default::default());

    // Stream via OS pipe so `ping` arrives while `mutate` is actively waiting for approval!
    let (server_r, mut client_w) = std::io::pipe().unwrap();
    let (client_r, server_w) = std::io::pipe().unwrap();
    let cfg = McpConfig {
        socket: sock.to_string_lossy().into_owned(),
        token: ws_token,
        default_wait_secs: 5,
    };
    let server_thread = std::thread::spawn(move || {
        serve_mcp(BufReader::new(server_r), server_w, cfg).unwrap();
    });

    let mut out_reader = BufReader::new(client_r);
    let mut read_resp = || -> Value {
        let mut line = String::new();
        out_reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };

    // Initialize + start a blocking mutate (wait_secs = 5) + immediately send ping.
    writeln!(
        client_w,
        "{}",
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","clientInfo":{"name":"Claude Desktop"}}})
    )
    .unwrap();
    assert_eq!(read_resp()["id"], 1);

    writeln!(
        client_w,
        "{}",
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"mutate","arguments":{"connection":"Local","statement":"DELETE FROM users WHERE id = 1","reason":"test","wait_secs":5}}})
    )
    .unwrap();
    writeln!(
        client_w,
        "{}",
        json!({"jsonrpc":"2.0","id":3,"method":"ping"})
    )
    .unwrap();
    client_w.flush().unwrap();

    // Ping (id 3) MUST respond BEFORE mutate finishes waiting!
    let first = read_resp();
    assert_eq!(first["id"], 3, "ping should not be blocked by pending mutate: {first:?}");

    // Approve the pending MCP request and verify client_name was recorded as "Claude Desktop".
    let approval_id = loop {
        if let Some(rec) = approvals.all_pending().await.first() {
            assert_eq!(rec.request.agent_name, "Claude Desktop");
            break rec.request.id.clone();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    approvals
        .decide(&approval_id, ApprovalDecision::Approve)
        .await
        .unwrap();

    let second = read_resp();
    assert_eq!(second["id"], 2);
    assert_eq!(second["result"]["isError"], false);
    assert!(
        second["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("\"executed\"")
    );

    drop(client_w);
    server_thread.join().unwrap();

    // Worktree-scoped token switches tools/list to 6 worktree tools (and omits annotations on 2024-11-05).
    let wt_token = handle.issue_token(SessionScope {
        connection_id: "c1".into(),
        connection_name: "Local".into(),
        engine: EngineKind::Postgres,
        env_tag: EnvTag::Local,
        database: "app".into(),
        access_mode: AccessMode::ReadOnly,
        agent_session_id: "s1".into(),
        agent_name: "Claude Code".into(),
        agent_query_timeout_secs: 30,
    });
    let wt_cfg = McpConfig {
        socket: sock.to_string_lossy().into_owned(),
        token: wt_token,
        default_wait_secs: 5,
    };
    let wt_res = tokio::task::spawn_blocking(move || {
        run_lines(
            wt_cfg,
            &[
                json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}),
                json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
                json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"status","arguments":{}}}),
            ],
        )
    })
    .await
    .unwrap();
    let wt_tools = by_id(&wt_res, &json!(2))["result"]["tools"]
        .as_array()
        .unwrap();
    assert_eq!(wt_tools.len(), 6);
    assert!(wt_tools[0].get("annotations").is_none());
    assert_eq!(by_id(&wt_res, &json!(3))["result"]["isError"], false);

    // Unreachable socket still handles tools/list cleanly and surfaces actionable error on tools/call.
    let dead_cfg = McpConfig {
        socket: dir.path().join("missing.sock").to_string_lossy().into_owned(),
        token: "any".into(),
        default_wait_secs: 5,
    };
    let dead_res = run_lines(
        dead_cfg,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"list_connections","arguments":{}}}),
        ],
    );
    assert_eq!(
        by_id(&dead_res, &json!(1))["result"]["tools"]
            .as_array()
            .unwrap()
            .len(),
        7
    );
    assert_eq!(by_id(&dead_res, &json!(2))["result"]["isError"], true);
    assert!(
        by_id(&dead_res, &json!(2))["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Manta desktop app is running")
    );

    handle.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_exposes_implicit_default_db_for_clickhouse_and_multi_engine_tool_docs() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("manta.sock");
    let approvals = ApprovalManager::new(Duration::from_secs(60));
    let (handle, _events) = BridgeServer::start(
        BridgeConfig::new(sock.clone()),
        Arc::new(MockProvider),
        approvals,
    )
    .await
    .unwrap();
    let tok = generate_token();
    handle.set_mcp_config(true, Some(tok.clone()), Default::default());
    handle.set_workspace_connections(vec![WorkspaceConnectionInfo {
        id: "ch1".into(),
        name: "Analytics CH".into(),
        engine: EngineKind::ClickHouse,
        env_tag: EnvTag::Local,
        access_mode: AccessMode::ReadOnly,
        default_database: None,
        agent_query_timeout_secs: 30,
    }]);

    let cfg = McpConfig {
        socket: sock.to_string_lossy().into_owned(),
        token: tok,
        default_wait_secs: 5,
    };
    let res = tokio::task::spawn_blocking(move || {
        run_lines(
            cfg,
            &[
                json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}),
                json!({"jsonrpc":"2.0","id":2,"method":"resources/list"}),
                json!({"jsonrpc":"2.0","id":3,"method":"tools/list"}),
            ],
        )
    })
    .await
    .unwrap();

    let resources = by_id(&res, &json!(2))["result"]["resources"]
        .as_array()
        .unwrap();
    assert!(
        resources
            .iter()
            .any(|r| r["uri"] == "manta://connection/ch1/default/schema"),
        "expected implicit ClickHouse default DB resource: {resources:?}"
    );

    let tools = by_id(&res, &json!(3))["result"]["tools"]
        .as_array()
        .unwrap();
    let query_tool = tools.iter().find(|t| t["name"] == "query").unwrap();
    let desc = query_tool["description"].as_str().unwrap();
    assert!(desc.contains("SQL"), "{desc}");
    assert!(desc.contains("db.<collection>"), "{desc}");
    assert!(desc.contains("Redis"), "{desc}");

    handle.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_worktree_tools_follow_cross_flag() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("bridge.sock");
    let (handle, _events) = BridgeServer::start(
        BridgeConfig::new(&sock),
        Arc::new(MockProvider),
        ApprovalManager::new(Duration::from_secs(60)),
    )
    .await
    .unwrap();
    let token = handle.issue_token(SessionScope {
        connection_id: "c1".into(),
        connection_name: "Local".into(),
        engine: EngineKind::Postgres,
        env_tag: EnvTag::Local,
        database: "app".into(),
        access_mode: AccessMode::ApprovalRequired,
        agent_session_id: "s1".into(),
        agent_name: "claude".into(),
        agent_query_timeout_secs: 30,
    });
    let list = |sock: String, token: String| {
        tokio::task::spawn_blocking(move || {
            let cfg = McpConfig {
                socket: sock,
                token,
                default_wait_secs: 5,
            };
            let res = run_lines(
                cfg,
                &[
                    json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}),
                    json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
                ],
            );
            by_id(&res, &json!(2))["result"]["tools"]
                .as_array()
                .unwrap()
                .clone()
        })
    };
    let sock_s = sock.to_string_lossy().into_owned();
    let names = |t: &[Value]| -> Vec<String> {
        t.iter()
            .map(|x| x["name"].as_str().unwrap().to_string())
            .collect()
    };

    let off = list(sock_s.clone(), token.clone()).await.unwrap();
    assert_eq!(
        names(&off),
        [
            "status",
            "get_schema",
            "query",
            "mutate",
            "wait_approval",
            "open_object"
        ]
    );
    assert!(
        off[2]["inputSchema"]["properties"]
            .get("connection")
            .is_none()
    );

    handle.set_agent_cross_connection(true);
    let on = list(sock_s, token).await.unwrap();
    let n = names(&on);
    assert!(
        n.contains(&"list_connections".to_string()) && n.contains(&"list_databases".to_string())
    );
    let q = on.iter().find(|t| t["name"] == "query").unwrap();
    assert!(q["inputSchema"]["properties"].get("connection").is_some());
    assert!(q["inputSchema"]["properties"].get("database").is_some());
    assert_eq!(q["inputSchema"]["required"], json!(["sql"]));
    handle.shutdown().await;
}
