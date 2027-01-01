use super::*;
use crate::FsToolset;
use harnx_blob_store::FileAttachmentStore;
use harnx_toolset::{
    ToolInvocation, ToolInvocationContext, ToolInvokeError, ToolProgress, ToolProgressHandle,
    ToolProgressKind, ToolProgressPatch,
};
use tokio_util::sync::CancellationToken;

const TOOL: &str = "create_attachment";

fn toolset(root: &TestDir) -> FsToolset {
    FsToolset::new(rwx_allowlist([root.path().to_path_buf()]))
}

/// What a worker sends with a call from session `session_id`.
fn from_session(session_id: &str) -> ToolInvocationContext {
    ToolInvocationContext {
        invoking_session: Some(harnx_toolset::SessionRef {
            agent: None,
            session_id: session_id.to_string(),
        }),
        ..Default::default()
    }
}

async fn invoke(
    toolset: &FsToolset,
    args: Value,
    context: ToolInvocationContext,
) -> Result<Value, ToolInvokeError> {
    toolset
        .invoke_with_context(ToolInvocation {
            tool: TOOL.to_string(),
            args,
            context,
            cancel: CancellationToken::new(),
        })
        .await
}

/// Call the tool the way a worker does, for a known session.
async fn failure(toolset: &FsToolset, args: Value) -> String {
    refusal(invoke(toolset, args, from_session("abcdef")).await)
}

fn refusal(result: Result<Value, ToolInvokeError>) -> String {
    match result {
        Err(ToolInvokeError::Recoverable(message)) => message,
        other => panic!("expected recoverable error, got {other:?}"),
    }
}

async fn listed(server: FsServer) -> Vec<Tool> {
    let connection = connect_server(server, vec![]).await;
    let peer = connection.client_service.peer();
    peer.list_tools(None).await.unwrap().tools
}

#[tokio::test]
async fn create_attachment_is_native_only_and_matches_direct_mcp() {
    let root = TestDir::new();
    assert!(crate::builtin_tool_specs()
        .iter()
        .all(|spec| spec.name != TOOL));
    let specs = toolset(&root).tools();
    let spec = specs.iter().find(|spec| spec.name == TOOL).unwrap();
    assert!(!spec.read_only_hint);
    assert_eq!(spec.kind(), Some(ToolProgressKind::Edit));
    // The host's 60 s default is too short for a large file on a slow broker.
    assert!(spec.timeout_secs.is_some_and(|secs| secs > 60));
    assert_eq!(spec.input_schema["required"], json!(["path"]));
    assert_eq!(spec.input_schema["additionalProperties"], false);
    let properties = spec.input_schema["properties"].as_object().unwrap();
    assert_eq!(properties.keys().collect::<Vec<_>>(), ["path", "mime_type"]);

    let tools = listed(make_server(root.path())).await;
    let tool = tools.iter().find(|tool| tool.name == TOOL).unwrap();
    assert_eq!(tool.schema_as_json_value(), spec.input_schema);
    assert_eq!(tool.description.as_deref(), Some(spec.description.as_str()));
    assert_eq!(
        tool.meta.as_ref().unwrap().0["call_template"],
        spec.meta.as_ref().unwrap()["call_template"]
    );
}

#[tokio::test]
async fn sandbox_transport_neither_lists_nor_dispatches_create_attachment() {
    let root = TestDir::new();
    let path = write_fixture(&root, "page.html", "<p>");
    let pod = toolset(&root).with_sandbox_transport();
    assert!(pod.tools().iter().all(|spec| spec.name != TOOL));
    let message = failure(&pod, json!({"path": path_string(&path)})).await;
    assert_eq!(message, "unknown tool: create_attachment");

    let server = make_server(root.path()).with_sandbox_transport();
    assert!(listed(server.clone())
        .await
        .iter()
        .all(|tool| tool.name != TOOL));
    let connection = connect_server(server, vec![]).await;
    let args = tool_args(json!({"path": path_string(&path)}));
    let error = connection
        .client_service
        .peer()
        .call_tool(CallToolRequestParams::new(TOOL).with_arguments(args))
        .await
        .expect_err("an unlisted tool is unknown, not a tool that failed");
    assert!(error.to_string().contains("unknown tool"), "{error}");
}

#[tokio::test]
async fn create_attachment_reports_a_missing_session_or_store() {
    let root = TestDir::new();
    let args = json!({"path": path_string(&write_fixture(&root, "a.txt", "a"))});
    let message = failure(&toolset(&root), args.clone()).await;
    assert!(message.contains("no NATS connection"), "{message}");

    let malformed = refusal(invoke(&toolset(&root), args.clone(), from_session("a/b")).await);
    assert!(malformed.contains("can't use"), "{malformed}");

    // Direct MCP and context-free callers have no session.
    let connection = connect_server(make_server(root.path()), vec![]).await;
    let result = connection
        .client_service
        .peer()
        .call_tool(CallToolRequestParams::new(TOOL).with_arguments(tool_args(args)))
        .await
        .unwrap();
    assert_eq!(result.is_error, Some(true));
    assert!(text_content(&result).contains("session identity"));
}

#[tokio::test]
async fn create_attachment_takes_no_session_argument() {
    let root = TestDir::new();
    let path = path_string(&write_fixture(&root, "a.txt", "a"));
    for args in [
        json!({"path": path, "session_id": "zzzzzz"}),
        json!({"path": path, "session": {"session_id": "zzzzzz"}}),
        json!({"path": path, "agent": "other"}),
        json!({}),
    ] {
        let message = failure(&toolset(&root), args).await;
        assert!(message.contains("invalid tool arguments"), "{message}");
    }
}

#[derive(Default)]
struct RecordingProgress(Mutex<Vec<ToolProgressPatch>>);

impl ToolProgress for RecordingProgress {
    fn update(&self, patch: ToolProgressPatch) {
        self.0.lock().unwrap().push(patch);
    }
}

/// The session picker shows the repository and branch from this observation.
#[tokio::test(flavor = "multi_thread")]
async fn nats_create_attachment_reports_edit_progress_and_file_repository() {
    harnx_core::require_nextest();
    let broker = harnx_test_bins::spawn_nats_server()
        .await
        .unwrap()
        .expect("nats-server required");
    let client = async_nats::connect(broker.url()).await.unwrap();
    let store = FileAttachmentStore::new(async_nats::jetstream::new(client), 1);

    let root = TestDir::new();
    let repo = root.path().canonicalize().unwrap().join("repo");
    std::fs::create_dir_all(repo.join("docs")).unwrap();
    init_git_repo(&repo);
    let page = repo.join("docs").join("page.html");
    std::fs::write(&page, "<p>").unwrap();

    let progress = Arc::new(RecordingProgress::default());
    let context = ToolInvocationContext {
        progress: ToolProgressHandle::new(progress.clone()),
        ..from_session("abcdef")
    };
    let toolset = toolset(&root).with_attachment_store(store);
    // Not canonical, so a location copied from the arguments would differ.
    let requested = repo.join("docs").join("..").join("docs").join("page.html");
    let result = invoke(&toolset, json!({"path": path_string(&requested)}), context)
        .await
        .unwrap();
    assert_eq!(result["isError"], false, "{result}");

    let patches = progress.0.lock().unwrap();
    assert_eq!(patches.len(), 1, "{patches:?}");
    assert_eq!(patches[0].kind, Some(ToolProgressKind::Edit));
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

/// Something with write access inside the allowlist keeps replacing a checked
/// directory with a link to one outside it. Reads may fail, but must never
/// return the outside file.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn racing_link_swaps_never_expose_a_file_outside_the_allowlist() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let root = TestDir::new();
    let outside = TestDir::new();
    write_fixture(&outside, "file", "secret");
    let (live, real, link) = (
        root.path().join("live"),
        root.path().join("real"),
        root.path().join("link"),
    );
    std::fs::create_dir(&live).unwrap();
    std::fs::write(live.join("file"), "allowed").unwrap();
    std::os::unix::fs::symlink(outside.path(), &link).unwrap();

    let done = Arc::new(AtomicBool::new(false));
    let swapper = {
        let (done, live) = (done.clone(), live.clone());
        std::thread::spawn(move || {
            while !done.load(Ordering::Relaxed) {
                std::fs::rename(&live, &real).unwrap();
                std::fs::rename(&link, &live).unwrap();
                std::fs::rename(&live, &link).unwrap();
                std::fs::rename(&real, &live).unwrap();
            }
        })
    };
    let server = make_server(root.path());
    let requested = path_string(&live.join("file"));
    let mut allowed = 0;
    for _ in 0..2000 {
        if let Ok(bytes) = server.read_regular_file(&requested, 1024).await {
            assert_eq!(bytes, b"allowed");
            allowed += 1;
        }
    }
    done.store(true, Ordering::Relaxed);
    swapper.join().unwrap();
    assert!(allowed > 0, "no read ever succeeded");
}
