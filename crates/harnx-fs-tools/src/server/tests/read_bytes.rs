use super::*;
use crate::server::sandbox_transport::{decode_read_bytes_reply, WRITE_MAX_BASE64_BYTES};
use crate::FsToolset;
use base64::{engine::general_purpose::STANDARD, Engine};
use harnx_core::safety::WRITE_MAX_BYTES;
use harnx_toolset::{
    ToolInvocation, ToolInvocationContext, ToolInvokeError, ToolProgressHandle, ToolProgressKind,
};
use tokio_util::sync::CancellationToken;

const TOOL: &str = "read_bytes";

fn pod_toolset(root: &Path) -> FsToolset {
    FsToolset::new(rwx_allowlist([root.to_path_buf()])).with_sandbox_transport()
}

async fn read_bytes(toolset: &FsToolset, args: Value) -> Result<Value, ToolInvokeError> {
    toolset.invoke(TOOL, args, CancellationToken::new()).await
}

async fn failure(toolset: &FsToolset, args: Value) -> String {
    match read_bytes(toolset, args).await {
        Err(ToolInvokeError::Recoverable(message)) => message,
        other => panic!("expected recoverable error, got {other:?}"),
    }
}

async fn path_failure(root: &TestDir, path: &Path) -> String {
    failure(
        &pod_toolset(root.path()),
        json!({"path": path_string(path)}),
    )
    .await
}

async fn call_over_mcp(server: FsServer, args: Value) -> Result<CallToolResult, String> {
    let connection = connect_server(server, vec![]).await;
    let request = CallToolRequestParams::new(TOOL).with_arguments(tool_args(args));
    let peer = connection.client_service.peer();
    peer.call_tool(request)
        .await
        .map_err(|error| error.to_string())
}

#[tokio::test]
async fn read_bytes_is_hidden_and_not_dispatchable_by_default() {
    let root = TestDir::new();
    let args = json!({"path": path_string(&write_fixture(&root, "a.txt", "a"))});
    let toolset = FsToolset::new(rwx_allowlist([root.path().to_path_buf()]));
    assert!(toolset.tools().iter().all(|spec| spec.name != TOOL));
    assert!(crate::builtin_tool_specs()
        .iter()
        .all(|spec| spec.name != TOOL));
    assert_eq!(
        failure(&toolset, args.clone()).await,
        "unknown tool: read_bytes"
    );

    let connection = connect_server(make_server(root.path()), vec![]).await;
    let peer = connection.client_service.peer();
    let listed = peer.list_tools(None).await.unwrap().tools;
    assert!(listed.iter().all(|tool| tool.name != TOOL));
    let error = call_over_mcp(make_server(root.path()), args)
        .await
        .expect_err("a disabled tool is unknown, not a tool that failed");
    assert!(error.contains("unknown tool"), "{error}");
}

#[tokio::test]
async fn read_bytes_sandbox_contract_matches_direct_mcp() {
    let root = TestDir::new();
    let specs = pod_toolset(root.path()).tools();
    let spec = specs.iter().find(|spec| spec.name == TOOL).unwrap();
    assert!(spec.read_only_hint);
    assert_eq!(spec.kind(), Some(ToolProgressKind::Read));

    let server = make_server(root.path()).with_sandbox_transport();
    let connection = connect_server(server, vec![]).await;
    let peer = connection.client_service.peer();
    let listed = peer.list_tools(None).await.unwrap().tools;
    let tool = listed.iter().find(|tool| tool.name == TOOL).unwrap();
    let schema = tool.schema_as_json_value();
    assert_eq!(schema, spec.input_schema);
    assert_eq!(schema["required"], json!(["path"]));
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["properties"].as_object().unwrap().len(), 1);
    assert_eq!(tool.description.as_deref(), Some(spec.description.as_str()));
}

#[tokio::test]
async fn read_bytes_returns_the_payload_once_and_only_as_structured_content() {
    let root = TestDir::new();
    let toolset = pod_toolset(root.path());
    for bytes in [
        b"\x89PNG\r\n\x1a\n\xff\0".as_slice(),
        "café\r\nexact UTF-8\n".as_bytes(),
        b"".as_slice(),
    ] {
        let path = write_fixture(&root, "payload.bin", bytes);
        let args = json!({"path": path_string(&path)});
        let encoded = STANDARD.encode(bytes);

        let result = read_bytes(&toolset, args.clone()).await.unwrap();
        assert_eq!(result["content"], json!([]));
        assert_eq!(result["structuredContent"], json!({"data_base64": encoded}));

        let server = make_server(root.path()).with_sandbox_transport();
        let reply = call_over_mcp(server, args).await.unwrap();
        assert!(reply.content.is_empty());
        assert_eq!(
            decode_read_bytes_reply(reply.structured_content).unwrap(),
            bytes
        );
    }
}

/// The gateway passes this observation on for `fs_create_attachment`, and the
/// session picker shows the repository from it.
#[tokio::test]
async fn read_bytes_reports_read_progress_and_the_file_repository() {
    let root = TestDir::new();
    let repo = root.path().canonicalize().unwrap().join("repo");
    std::fs::create_dir_all(repo.join("docs")).unwrap();
    init_git_repo(&repo);
    let page = repo.join("docs").join("page.html");
    std::fs::write(&page, "<p>").unwrap();

    let progress = Arc::new(RecordingProgress::default());
    // Not canonical, so a location copied from the arguments would differ.
    let requested = repo.join("docs").join("..").join("docs").join("page.html");
    let result = pod_toolset(root.path())
        .invoke_with_context(ToolInvocation {
            tool: TOOL.to_string(),
            args: json!({"path": path_string(&requested)}),
            context: ToolInvocationContext {
                progress: ToolProgressHandle::new(progress.clone()),
                ..Default::default()
            },
            cancel: CancellationToken::new(),
        })
        .await
        .unwrap();

    let patches = progress.0.lock().unwrap();
    assert_eq!(patches.len(), 1, "{patches:?}");
    assert_eq!(patches[0].kind, Some(ToolProgressKind::Read));
    let locations = patches[0].locations.as_ref().unwrap();
    assert_eq!(locations.len(), 1);
    assert_eq!(locations[0].path, page);
    let observation = &result["_meta"][EXECUTION_CONTEXT_NAMESPACE];
    assert_eq!(
        observation["working_directory"],
        path_string(&repo.join("docs"))
    );
    assert_eq!(
        observation["repository"]["worktree_root"],
        path_string(&repo),
        "{observation}"
    );
}

#[tokio::test]
async fn read_bytes_path_errors_are_recoverable() {
    let root = TestDir::new();
    let outside = TestDir::new();
    let secret = write_fixture(&outside, "secret.txt", "outside");
    for (path, expected) in [
        (secret, "outside allowed read paths"),
        (root.path().to_path_buf(), "regular file"),
        (root.path().join("missing.txt"), "missing.txt"),
    ] {
        let message = path_failure(&root, &path).await;
        assert!(message.contains(expected), "{message}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn read_bytes_does_not_follow_a_symlink_out_of_the_allowlist() {
    let root = TestDir::new();
    let outside = TestDir::new();
    let secret = write_fixture(&outside, "secret.txt", "outside");
    let link = root.path().join("link.txt");
    std::os::unix::fs::symlink(secret, &link).unwrap();
    let message = path_failure(&root, &link).await;
    assert!(message.contains("outside allowed read paths"), "{message}");
}

#[tokio::test]
async fn read_bytes_rejects_a_file_one_byte_over_the_limit() {
    let root = TestDir::new();
    let path = root.path().join("sparse.bin");
    let file = std::fs::File::create(&path).unwrap();
    file.set_len(WRITE_MAX_BYTES as u64 + 1).unwrap();
    let message = path_failure(&root, &path).await;
    assert!(
        message.contains("larger than the 100.0MB limit"),
        "{message}"
    );
}

#[tokio::test]
async fn read_bytes_bad_arguments_are_recoverable() {
    let root = TestDir::new();
    let path = path_string(&write_fixture(&root, "a.txt", "a"));
    for args in [
        json!({}),
        json!({"path": null}),
        json!({"path": 1}),
        json!({"path": path, "offset": 1}),
    ] {
        let message = failure(&pod_toolset(root.path()), args.clone()).await;
        assert!(message.contains("invalid tool arguments"), "{message}");
        let server = make_server(root.path()).with_sandbox_transport();
        let reply = call_over_mcp(server, args).await.unwrap();
        assert_eq!(reply.is_error, Some(true));
    }
}

#[test]
fn decode_read_bytes_reply_rejects_unusable_replies_without_quoting_them() {
    let over_encoded_limit = "A".repeat(WRITE_MAX_BASE64_BYTES + 4);
    for (reply, expected) in [
        (None, "no structured content"),
        (Some(json!("AA==")), "no structured content"),
        (Some(json!({})), "no data_base64"),
        (Some(json!({"data_base64": 7})), "not a string"),
        (
            Some(json!({"data_base64": "secret payload!"})),
            "Invalid base64 data",
        ),
        (
            Some(json!({"data_base64": over_encoded_limit})),
            "Encoded content too large",
        ),
    ] {
        let error = decode_read_bytes_reply(reply).unwrap_err();
        assert!(error.contains(expected), "{error}");
        assert!(!error.contains("secret payload"), "{error}");
        assert!(error.len() < 200);
    }
    // The decoder's own message would name the symbol it stopped at.
    let error = decode_read_bytes_reply(Some(json!({"data_base64": "secret payload!"})));
    assert_eq!(error.unwrap_err(), "Invalid base64 data");
}

#[test]
fn decode_read_bytes_reply_bounds_the_decoded_size_too() {
    // WRITE_MAX_BYTES % 3 == 1, so with one padding character fewer the same
    // encoded length holds one byte too many.
    let mut encoded = "A".repeat(WRITE_MAX_BASE64_BYTES - 1);
    encoded.push('=');
    let error = decode_read_bytes_reply(Some(json!({"data_base64": encoded}))).unwrap_err();
    assert!(error.contains("Decoded content too large"), "{error}");
}
