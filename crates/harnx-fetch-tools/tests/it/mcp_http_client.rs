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

async fn spawn_server() -> McpHttpServer {
    let bin = std::env::var("CARGO_BIN_EXE_harnx-fetch-tools")
        .expect("CARGO_BIN_EXE_harnx-fetch-tools must be set");
    let command = std::process::Command::new(bin);
    McpHttpServer::spawn(command)
        .await
        .expect("start fetch-tools")
}

#[tokio::test]
async fn http_mode_lists_tools_and_returns_ssrf_as_tool_error() {
    let server = spawn_server().await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let config = StreamableHttpClientTransportConfig::with_uri(server.url());
    let transport = StreamableHttpClientTransport::with_client(client, config);
    let service = rmcp::service::serve_client(TestClient, transport)
        .await
        .expect("connect MCP client");
    let peer = service.peer().clone();

    let names = peer
        .list_tools(None)
        .await
        .unwrap()
        .tools
        .into_iter()
        .map(|tool| tool.name.into_owned())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [
            "fetch_html",
            "fetch_markdown",
            "fetch_txt",
            "fetch_json",
            "fetch_readable",
            "fetch_youtube_transcript"
        ]
    );

    let blocked = peer
        .call_tool(
            CallToolRequestParams::new("fetch_html").with_arguments(
                json!({"url":"http://127.0.0.1:9/private"})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await
        .expect("domain failures are tool results");
    assert_eq!(blocked.is_error, Some(true));
    let message = blocked
        .content
        .iter()
        .find_map(|content| content.as_text().map(|text| text.text.as_str()))
        .unwrap();
    assert!(
        message.contains("blocked by private-IP policy"),
        "{message}"
    );

    let error = peer
        .call_tool(CallToolRequestParams::new("missing"))
        .await
        .expect_err("unknown tool is protocol invalid_params");
    match error {
        ServiceError::McpError(error) => assert_eq!(error.code, ErrorCode::INVALID_PARAMS),
        other => panic!("expected invalid_params, got {other:?}"),
    }

    service.cancel().await.unwrap();
}
