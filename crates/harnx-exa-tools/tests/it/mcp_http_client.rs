//! HTTP-mode integration tests for harnx-exa-tools.
use harnx_test_bins::McpHttpServer;
use rmcp::handler::client::ClientHandler;
use rmcp::model::{
    CallToolRequestParams, ClientCapabilities, ErrorCode, Implementation, InitializeRequestParams,
};
use rmcp::service::ServiceError;
use rmcp::transport::streamable_http_client::{
    StreamableHttpClientTransport, StreamableHttpClientTransportConfig,
};
use serde_json::json;

struct TestClient;

impl ClientHandler for TestClient {
    fn get_info(&self) -> InitializeRequestParams {
        InitializeRequestParams::new(
            ClientCapabilities::default(),
            Implementation::new("test-client", env!("CARGO_PKG_VERSION")),
        )
    }
}

async fn spawn_exa_server() -> McpHttpServer {
    let bin = std::env::var("CARGO_BIN_EXE_harnx-exa-tools")
        .expect("CARGO_BIN_EXE_harnx-exa-tools must be set");
    let mut command = std::process::Command::new(bin);
    command
        .args([
            "--max-result-bytes=2048",
            "--result-shape",
            "text",
            "--tool-result-policy=web_fetch_exa=max_bytes:1024",
            "--no-retain-result",
            "--no-result-outline",
        ])
        .env_remove("EXA_API_KEY");
    McpHttpServer::spawn(command)
        .await
        .expect("start exa-tools")
}

#[tokio::test]
async fn exa_tools_http_initialize_list_and_reject_unknown_tool() {
    let server = spawn_exa_server().await;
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

    let info = peer.peer_info().expect("peer info after handshake");
    assert!(info.capabilities.tools.is_some());

    let tools = peer.list_tools(None).await.expect("list_tools");
    let tool_names = tools
        .tools
        .iter()
        .map(|tool| tool.name.as_ref())
        .collect::<Vec<_>>();
    assert!(tool_names.contains(&"web_search_exa"), "{tool_names:?}");
    assert!(tool_names.contains(&"web_fetch_exa"), "{tool_names:?}");
    assert_eq!(tool_names.len(), 2);

    let missing_key = peer
        .call_tool(
            CallToolRequestParams::new("web_search_exa").with_arguments(
                json!({"query": "rust"})
                    .as_object()
                    .expect("arguments are an object")
                    .clone(),
            ),
        )
        .await
        .expect("known-tool failures are MCP tool results");
    assert_eq!(missing_key.is_error, Some(true));
    let error_text = missing_key
        .content
        .iter()
        .find_map(|content| content.as_text().map(|text| text.text.as_str()))
        .expect("error result contains text");
    assert_eq!(
        error_text,
        "❌ Error: EXA_API_KEY is not set. Get a key at https://exa.ai and set it in ~/.local/share/harnx/.env"
    );

    let error = peer
        .call_tool(CallToolRequestParams::new("nonexistent_tool"))
        .await
        .expect_err("unknown tool should fail");
    match error {
        ServiceError::McpError(error) => assert_eq!(error.code, ErrorCode::INVALID_PARAMS),
        other => panic!("expected MCP invalid_params error, got {other:?}"),
    }

    service.cancel().await.expect("cancel client");
}
