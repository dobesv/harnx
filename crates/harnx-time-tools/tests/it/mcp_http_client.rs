//! HTTP-mode integration tests for harnx-time-tools.
use harnx_test_bins::McpHttpServer;
use rmcp::handler::client::ClientHandler;
use rmcp::model::{
    CallToolRequestParams, ClientCapabilities, ErrorCode, Implementation, InitializeRequestParams,
};
use rmcp::service::ServiceError;
use rmcp::transport::streamable_http_client::{
    StreamableHttpClientTransport, StreamableHttpClientTransportConfig,
};
use serde_json::Map;

struct TestClient;

impl ClientHandler for TestClient {
    fn get_info(&self) -> InitializeRequestParams {
        InitializeRequestParams::new(
            ClientCapabilities::default(),
            Implementation::new("test-client", env!("CARGO_PKG_VERSION")),
        )
    }
}

async fn spawn_time_server() -> McpHttpServer {
    let bin = std::env::var("CARGO_BIN_EXE_harnx-time-tools")
        .expect("CARGO_BIN_EXE_harnx-time-tools must be set");
    let command = std::process::Command::new(bin);
    McpHttpServer::spawn(command)
        .await
        .expect("start time-tools")
}

#[tokio::test]
async fn time_tools_http_initialize_list_call_unknown() {
    let server = spawn_time_server().await;
    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("build reqwest client");
    let config = StreamableHttpClientTransportConfig::with_uri(server.url());
    let transport = StreamableHttpClientTransport::with_client(client, config);

    let service = rmcp::service::serve_client(TestClient, transport)
        .await
        .expect("connect rmcp client");
    let peer = service.peer().clone();

    // 1. Initialize succeeds (peer_info already populated by serve_client)
    let info = peer.peer_info().expect("peer info after handshake");
    assert!(
        info.capabilities.tools.is_some(),
        "server should advertise tools capability"
    );

    // 2. list_tools returns expected tools
    let tools = peer.list_tools(None).await.expect("list_tools");
    let tool_names: Vec<_> = tools.tools.iter().map(|t| t.name.as_ref()).collect();
    assert!(
        tool_names.contains(&"get_current_time"),
        "missing get_current_time"
    );
    assert!(tool_names.contains(&"convert_time"), "missing convert_time");

    // 3. Representative call_tool succeeds (deterministic/offline)
    let mut args = Map::new();
    args.insert("timezone".to_string(), serde_json::json!("UTC"));
    let result = peer
        .call_tool(CallToolRequestParams::new("get_current_time").with_arguments(args))
        .await
        .expect("call_tool get_current_time");
    assert_ne!(
        result.is_error,
        Some(true),
        "get_current_time should succeed"
    );
    assert!(!result.content.is_empty(), "result should have content");

    // 4. Unknown tool returns JSON-RPC -32602 invalid_params
    let err = peer
        .call_tool(CallToolRequestParams::new("nonexistent_tool"))
        .await
        .expect_err("unknown tool should fail");
    match err {
        ServiceError::McpError(error) => {
            assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
        }
        other => panic!("expected MCP invalid_params error, got {other:?}"),
    }

    service.cancel().await.expect("cancel client");
}
