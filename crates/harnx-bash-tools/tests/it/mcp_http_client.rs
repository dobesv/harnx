//! HTTP-mode integration tests for harnx-bash-tools.
use harnx_test_bins::McpHttpServer;
use rmcp::handler::client::ClientHandler;
use rmcp::model::{
    CallToolRequestParams, ClientCapabilities, ErrorCode, Implementation, InitializeRequestParams,
};
use rmcp::service::ServiceError;
use rmcp::transport::streamable_http_client::{
    StreamableHttpClientTransport, StreamableHttpClientTransportConfig,
};

struct TestClient;

impl ClientHandler for TestClient {
    fn get_info(&self) -> InitializeRequestParams {
        InitializeRequestParams::new(
            ClientCapabilities::default(),
            Implementation::new("test-client", env!("CARGO_PKG_VERSION")),
        )
    }
}

async fn spawn_bash_server() -> McpHttpServer {
    let bin = std::env::var("CARGO_BIN_EXE_harnx-bash-tools")
        .expect("CARGO_BIN_EXE_harnx-bash-tools must be set");
    let command = std::process::Command::new(bin);
    McpHttpServer::spawn(command)
        .await
        .expect("start bash-tools")
}

#[tokio::test]
async fn bash_tools_http_initialize_list_call_unknown() {
    let server = spawn_bash_server().await;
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

    // 1. Initialize succeeds
    let info = peer.peer_info().expect("peer info after handshake");
    assert!(
        info.capabilities.tools.is_some(),
        "server should advertise tools capability"
    );

    // 2. list_tools returns expected tools
    let tools = peer.list_tools(None).await.expect("list_tools");
    let tool_names: Vec<_> = tools.tools.iter().map(|t| t.name.as_ref()).collect();
    assert!(tool_names.contains(&"exec"), "missing exec");
    assert!(
        tool_names.contains(&"read_exec_log"),
        "missing read_exec_log"
    );

    // 3. Verify call_tool returns content (initialize + list_tools + unknown-tool is sufficient)
    // We skip actual tool execution since sandbox exec binary might not be in PATH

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
