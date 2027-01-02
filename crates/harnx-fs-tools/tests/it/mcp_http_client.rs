//! HTTP-mode integration tests for harnx-fs-tools.
use harnx_test_bins::McpHttpServer;
use rmcp::handler::client::ClientHandler;
use rmcp::model::{
    CallToolRequestParams, ClientCapabilities, ErrorCode, Implementation, InitializeRequestParams,
    RequestParamsMeta,
};
use rmcp::service::ServiceError;
use rmcp::transport::streamable_http_client::{
    StreamableHttpClientTransport, StreamableHttpClientTransportConfig,
};

pub(crate) struct TestClient;

impl ClientHandler for TestClient {
    fn get_info(&self) -> InitializeRequestParams {
        InitializeRequestParams::new(
            ClientCapabilities::default(),
            Implementation::new("test-client", env!("CARGO_PKG_VERSION")),
        )
    }
}

async fn spawn_fs_server(args: &[&str], sandbox_env: bool) -> McpHttpServer {
    let bin = std::env::var("CARGO_BIN_EXE_harnx-fs-tools")
        .expect("CARGO_BIN_EXE_harnx-fs-tools must be set");
    let mut command = std::process::Command::new(bin);
    command
        .args(args)
        .env(
            "HARNX_FS_SANDBOX_TRANSPORT",
            if sandbox_env { "1" } else { "0" },
        )
        .env("HARNX_NATS_URL", "invalid NATS URL");
    McpHttpServer::spawn(command).await.expect("start fs-tools")
}

type Client = rmcp::service::RunningService<rmcp::RoleClient, TestClient>;

pub(crate) async fn connect_client(url: &str) -> Client {
    try_connect_client(url).await.unwrap()
}

pub(crate) async fn try_connect_client(url: &str) -> Result<Client, String> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("build reqwest client");
    let config = StreamableHttpClientTransportConfig::with_uri(url);
    let transport = StreamableHttpClientTransport::with_client(client, config);

    rmcp::service::serve_client(TestClient, transport)
        .await
        .map_err(|error| format!("connect rmcp client: {error}"))
}

#[tokio::test]
async fn fs_tools_http_structural_script_results_and_model_selection() {
    let dir = tempfile::tempdir().unwrap();
    let server = spawn_fs_server(&["--allow-read", dir.path().to_str().unwrap()], false).await;
    let service = connect_client(server.url()).await;
    for (name, source, qualified, expected) in [
        (
            "guide.md",
            "# Guide\n## Setup\nscoped instructions\n",
            "Guide > Setup",
            "2: ## Setup\n3: scoped instructions\n",
        ),
        ("config.json", "{\"items\": [42]}", "/items/0", "1: 42"),
        (
            "config.yaml",
            "---\nitems:\n  - 42\n",
            "/0/items/0",
            "3:   - 42\n",
        ),
    ] {
        let file = dir.path().join(name);
        std::fs::write(&file, source).unwrap();
        let mut request = CallToolRequestParams::new("read").with_arguments(
            serde_json::json!({"path":file, "view":"outline"})
                .as_object()
                .unwrap()
                .clone(),
        );
        request
            .meta_mut()
            .get_or_insert_with(rmcp::model::RequestMetaObject::new)
            .insert("harnx:structured_result".into(), serde_json::json!(true));
        let outline = service.peer().call_tool(request).await.unwrap();
        let fields = outline.structured_content.unwrap();
        assert_eq!(fields["parse_complete"], true);
        let entry = fields["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["qualified"] == qualified)
            .unwrap();
        let request = CallToolRequestParams::new("read").with_arguments(
            serde_json::json!({"path":file, "select":entry["id"]})
                .as_object()
                .unwrap()
                .clone(),
        );
        let selected = service.peer().call_tool(request).await.unwrap();
        assert!(selected.structured_content.is_none());
        assert_eq!(selected.content[0].as_text().unwrap().text, expected);
    }
    service.cancel().await.unwrap();
}

#[tokio::test]
async fn fs_tools_http_ranked_grep_preserves_source_rows_and_structured_results() {
    use serde_json::json;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("guide.md");
    std::fs::write(&path, "# Decisions\nTag[Blue]\n").unwrap();
    let server = spawn_fs_server(&["--allow-read", dir.path().to_str().unwrap()], true).await;
    let service = connect_client(server.url()).await;
    let peer = service.peer();
    // A server that drops the mode will try to compile an invalid regex.
    let mut args = json!({"path":dir.path(), "pattern":"tag["});
    let legacy =
        CallToolRequestParams::new("grep").with_arguments(args.as_object().unwrap().clone());
    assert_eq!(peer.call_tool(legacy).await.unwrap().is_error, Some(true));
    args["mode"] = json!("ranked");
    let mut request =
        CallToolRequestParams::new("grep").with_arguments(serde_json::from_value(args).unwrap());
    let model = peer.call_tool(request.clone()).await.unwrap();
    assert_ne!(model.is_error, Some(true), "{model:?}");
    assert!(model.structured_content.is_none());
    let text = &model.content[0].as_text().unwrap().text;
    assert!(
        text.lines().any(|line| line == "guide.md:2: Tag[Blue]"),
        "{text}"
    );
    assert!(text.contains("Decisions"), "{text}");
    assert!(text.to_ascii_lowercase().contains("docs"), "{text}");

    request
        .meta_mut()
        .get_or_insert_with(rmcp::model::RequestMetaObject::new)
        .insert("harnx:structured_result".into(), json!(true));
    let script = peer.call_tool(request).await.unwrap();
    let fields = script.structured_content.unwrap();
    assert_eq!(fields["exit_code"], 0);
    let row = &fields["matches"][0];
    assert_eq!(std::path::Path::new(row["path"].as_str().unwrap()), path);
    assert_eq!(row["line"], 2);
    assert_eq!(row["text"], "Tag[Blue]");
    assert_eq!(row["group"], "docs");
    assert!(row["symbol"].as_str().unwrap().contains("Decisions"));
    service.cancel().await.unwrap();
}

#[tokio::test]
async fn fs_tools_http_initialize_list_call_unknown() {
    let server = spawn_fs_server(&[], false).await;
    let service = connect_client(server.url()).await;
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
    assert!(tool_names.contains(&"read"), "missing read");
    assert!(tool_names.contains(&"write"), "missing write");

    for private in ["write_bytes", "read_bytes"] {
        assert!(
            !tool_names.contains(&private),
            "{private} leaked by default"
        );
    }

    for tool in ["nonexistent_tool", "write_bytes", "read_bytes"] {
        let err = peer
            .call_tool(CallToolRequestParams::new(tool))
            .await
            .expect_err("unknown tool should fail");
        match err {
            ServiceError::McpError(error) => {
                assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
            }
            other => panic!("expected MCP invalid_params error, got {other:?}"),
        }
    }

    service.cancel().await.expect("cancel client");
}

async fn write_bytes_round_trip_over_http(size: usize, args: &[&str], sandbox_env: bool) {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use serde_json::json;

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("nested/payload.bin");
    let root_arg = root.path().to_str().unwrap();
    let mut server_args = vec!["--allow-write", root_arg];
    server_args.extend_from_slice(args);
    let server = spawn_fs_server(&server_args, sandbox_env).await;
    let service = connect_client(server.url()).await;
    let tools = service.peer().list_tools(None).await.expect("list_tools");
    assert!(tools.tools.iter().any(|tool| tool.name == "write_bytes"));

    let bytes = vec![0xff; size];
    let arguments = json!({"path": path, "data_base64": STANDARD.encode(&bytes)});
    let result = service
        .peer()
        .call_tool(
            CallToolRequestParams::new("write_bytes")
                .with_arguments(serde_json::from_value(arguments).unwrap()),
        )
        .await
        .expect("write_bytes HTTP call");
    assert_ne!(result.is_error, Some(true), "{result:?}");
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert!(serde_json::to_string(&result).unwrap().len() < 8192);

    let invalid = json!({"path": path, "data_base64": "invalid base64!"});
    let result = service
        .peer()
        .call_tool(
            CallToolRequestParams::new("write_bytes")
                .with_arguments(serde_json::from_value(invalid).unwrap()),
        )
        .await
        .expect("bad base64 must be recoverable over HTTP");
    assert_eq!(result.is_error, Some(true));
    assert_eq!(std::fs::read(path).unwrap(), bytes);
    service.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn fs_tools_http_write_bytes_exceeds_default_body_limit() {
    write_bytes_round_trip_over_http(8 * 1024 * 1024, &["--sandbox-transport"], false).await;
}

#[tokio::test]
async fn fs_tools_http_write_bytes_sandbox_env_enables_transport_and_body_limit() {
    write_bytes_round_trip_over_http(8 * 1024 * 1024, &[], true).await;
}

#[tokio::test]
async fn fs_tools_http_default_mode_preserves_request_body_limit() {
    let server = spawn_fs_server(&[], false).await;
    let service = connect_client(server.url()).await;
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(server.url())
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", "2025-06-18")
        .json(&serde_json::json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {"name": "write_bytes", "arguments": {
                "path": "unused", "data_base64": "A".repeat(4 * 1024 * 1024),
            }},
        }))
        .send()
        .await
        .expect("send body exceeding default RMCP limit");
    assert_eq!(response.status(), reqwest::StatusCode::PAYLOAD_TOO_LARGE);
    service.cancel().await.expect("cancel client");
}

#[tokio::test]
#[ignore = "full 100 MiB payload; run explicitly to check the transport boundary"]
async fn fs_tools_http_write_bytes_full_limit() {
    write_bytes_round_trip_over_http(
        harnx_core::safety::WRITE_MAX_BYTES,
        &["--sandbox-transport"],
        false,
    )
    .await;
}
