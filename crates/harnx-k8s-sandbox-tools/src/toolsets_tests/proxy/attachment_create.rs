//! `create_attachment` reads the file through the pod's private `read_bytes`
//! tool and stores it in the gateway. A pod has no NATS access and doesn't know
//! the calling session.
use super::*;
use crate::mcp::{McpCallerConfig, StreamableHttpMcpCaller};
use base64::{engine::general_purpose::STANDARD, Engine};
use harnx_blob_store::media::{optional_attachments_bucket, session_attachment_summary};
use harnx_blob_store::FileAttachmentStore;
use harnx_core::cid_url::{CidUrl, SessionRef};
use harnx_core::execution_context::EXECUTION_CONTEXT_NAMESPACE;
use harnx_core::safety::WRITE_MAX_BYTES;
use harnx_fs_tools::FsToolset;
use harnx_toolset::CAPABILITY_STRUCTURED_RESULT;

#[path = "attachment_create/pod.rs"]
mod pod;
#[path = "attachment_create/pod_replies.rs"]
mod pod_replies;
#[path = "attachment_create/raw_pod.rs"]
mod raw_pod;

const TOOL: &str = "create_attachment";
const SESSION: &str = "session-create";
const CLAIM: &str = "claim-create";

/// What a worker sends with a call from `session`.
fn context(session: &str) -> ToolInvocationContext {
    ToolInvocationContext {
        invoking_session_id: Some(harnx_core::session_identity::session_key(
            Some("coder"),
            session,
        )),
        invoking_session: Some(harnx_toolset::SessionRef {
            agent: Some("coder".into()),
            session_id: session.into(),
        }),
        capabilities: BTreeSet::from([EXECUTION_CONTEXT_NAMESPACE.to_string()]),
        ..Default::default()
    }
}

fn invocation(args: Value) -> ToolInvocation {
    ToolInvocation {
        tool: TOOL.into(),
        args,
        context: context(SESSION),
        cancel: CancellationToken::new(),
    }
}

fn read_reply(bytes: &[u8]) -> Value {
    json!({"content": [], "structuredContent": {"data_base64": STANDARD.encode(bytes)}})
}

/// Where the pod read the file, in the form `harnx-fs-tools` reports it.
fn observation() -> Value {
    json!({
        "version": 1,
        "observed_at": "2026-01-02T03:04:05Z",
        "workspace_root": "/workspace",
        "working_directory": "/workspace/repo",
        "repository": {"worktree_root": "/workspace/repo", "branch": "main"},
    })
}

fn recoverable_message(result: Result<Value, ToolInvokeError>) -> String {
    match result {
        Err(ToolInvokeError::Recoverable(message)) => message,
        other => panic!("expected a recoverable error, got {other:?}"),
    }
}

async fn start() -> Result<ToolsetFixture> {
    harnx_core::require_nextest();
    Ok(ToolsetFixture::start(SESSION, Some(CLAIM))
        .await?
        .expect("nats-server required"))
}

/// A gateway whose claim is the pod listening on `port`, called through the
/// production MCP caller.
async fn gateway_to(port: u16) -> Result<ToolsetFixture> {
    harnx_core::require_nextest();
    let caller = StreamableHttpMcpCaller::with_config(McpCallerConfig {
        fs_port: port,
        ..Default::default()
    })?;
    let setup = FixtureSetup {
        ports: SandboxPorts {
            fs: port,
            ..Default::default()
        },
        caller: Some(Arc::new(caller)),
        ..Default::default()
    };
    let fixture = ToolsetFixture::start_with(SESSION, Some(CLAIM), setup)
        .await?
        .expect("nats-server required");
    *fixture.api.pod_ip.lock() = Some("127.0.0.1".to_string());
    Ok(fixture)
}

impl ToolsetFixture {
    fn reply(&self, reply: Result<Value, McpCallError>) {
        self.caller.responses.lock().push_back(reply);
    }

    async fn create(&self, args: Value) -> Result<Value, ToolInvokeError> {
        self.fs.invoke_with_context(invocation(args)).await
    }

    async fn stored_files(&self, session: &str) -> Result<usize> {
        let jetstream = self.metadata.jetstream();
        let Some(bucket) = optional_attachments_bucket(jetstream).await? else {
            return Ok(0);
        };
        let owner = SessionRef::new(Some("coder".into()), session.into())?.owner();
        Ok(session_attachment_summary(&bucket, &owner).await?.count)
    }

    /// The bytes and MIME type a later prompt would read for `result`'s link.
    async fn read_back(&self, result: &Value) -> Result<(CidUrl, Vec<u8>, String)> {
        let link = &result["content"][1];
        assert_eq!(link["type"], "resource_link", "{result}");
        let url = CidUrl::parse(link["uri"].as_str().unwrap())?;
        let blob = harnx_blob_store::resolve(self.metadata.jetstream(), &url).await?;
        assert_eq!(link["mimeType"], blob.mime_type);
        Ok((url, blob.bytes, blob.mime_type))
    }
}

fn digest(url: &CidUrl) -> String {
    url.to_string().rsplit('/').next().unwrap().to_string()
}

/// The digest a worker computes before it accepts a hydrated attachment.
fn worker_digest(mime_type: &str, bytes: &[u8]) -> String {
    let data_url = format!("data:{mime_type};base64,{}", STANDARD.encode(bytes));
    let cid = harnx_core::attachments::cid_for_data_url(&data_url);
    cid.rsplit(['/', ':']).next().unwrap().to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn nats_gateway_offers_create_attachment_and_hides_the_byte_tools() -> Result<()> {
    harnx_core::require_nextest();
    let custom = SandboxToolsetNames {
        bash: "fs".into(),
        fs: "workspace".into(),
        sandbox: "review_sandbox".into(),
    };
    for names in [SandboxToolsetNames::default(), custom] {
        let fixture = ToolsetFixture::start_with_names(SESSION, Some(CLAIM), names)
            .await?
            .expect("nats-server required");
        for toolset in [&fixture.fs, &fixture.bash, &fixture.sandbox] {
            let specs = toolset.tools();
            assert!(!specs.iter().any(|spec| spec.name.ends_with("_bytes")));
            let offers = specs.iter().any(|spec| spec.name == TOOL);
            assert_eq!(offers, toolset.name() == fixture.fs.name());
        }
        for private in ["read_bytes", "write_bytes"] {
            let result = fixture
                .fs
                .invoke(
                    private,
                    json!({"path": "/workspace/a"}),
                    CancellationToken::new(),
                )
                .await;
            let message = recoverable_message(result);
            assert!(message.contains("unknown"), "{message}");
        }
        assert!(fixture.caller.calls.lock().is_empty());

        fixture.reply(Ok(read_reply(b"custom names")));
        fixture.create(json!({"path": "/workspace/a.txt"})).await?;
        assert_eq!(fixture.stored_files(SESSION).await?, 1);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn nats_create_attachment_contract_matches_the_local_tool() -> Result<()> {
    let fixture = start().await?;
    let store = FileAttachmentStore::new(fixture.metadata.jetstream().clone(), 1);
    let local = FsToolset::new(Default::default())
        .with_attachment_store(store)
        .tools();
    let local = local.iter().find(|spec| spec.name == TOOL).unwrap();
    let specs = fixture.fs.tools();
    let spec = specs.iter().find(|spec| spec.name == TOOL).unwrap();

    assert_eq!(spec.timeout_secs, Some(600));
    assert_eq!(spec.timeout_secs, local.timeout_secs);
    assert_eq!(spec.kind(), local.kind());
    assert_eq!(spec.read_only_hint, local.read_only_hint);
    assert_eq!(
        spec.input_schema["required"],
        local.input_schema["required"]
    );
    assert_eq!(spec.input_schema["additionalProperties"], false);
    let mut properties = spec.input_schema["properties"].as_object().unwrap().clone();
    assert!(properties.remove("sandbox_id").is_some());
    assert_eq!(Value::Object(properties), local.input_schema["properties"]);
    // The staging directories differ: the pod's fs server can't read its /tmp.
    assert!(spec.description.contains("/workspace/"));
    assert!(!spec.description.contains("/tmp"));
    Ok(())
}

/// The same file through both tools gives the same bytes, type and digest.
#[tokio::test(flavor = "multi_thread")]
async fn nats_create_attachment_stores_what_the_local_tool_stores() -> Result<()> {
    let fixture = start().await?;
    let root = tempfile::tempdir()?;
    let mut allowlist = harnx_tool_allow::ResolvedAllowlist::new();
    allowlist.insert_rwx(root.path());
    let store = FileAttachmentStore::new(fixture.metadata.jetstream().clone(), 1);
    let local = FsToolset::new(allowlist).with_attachment_store(store);

    for (name, mime_type, bytes) in [
        ("page.html", None, "<p>café</p>\r\n".as_bytes()),
        ("image.png", None, b"\x89PNG\r\n\x1a\n\xff\0"),
        ("module.ts", None, b"export const a = 1;\n"),
        ("no-extension", None, b"\xff\xfe\0"),
        ("empty.txt", None, b""),
        ("report.bin", Some("text/csv"), b"a,b\n1,2\n"),
    ] {
        let path = root.path().join(name);
        std::fs::write(&path, bytes)?;
        let mut args = json!({"path": path});
        if let Some(mime_type) = mime_type {
            args["mime_type"] = json!(mime_type);
        }
        let expected = local
            .invoke_with_context(ToolInvocation {
                context: context("session-local"),
                ..invocation(args.clone())
            })
            .await?;
        fixture.reply(Ok(read_reply(bytes)));
        let result = fixture.create(args).await?;

        let (local_url, local_bytes, local_mime) = fixture.read_back(&expected).await?;
        let (url, stored, stored_mime) = fixture.read_back(&result).await?;
        assert_eq!(stored, bytes, "{name}");
        assert_eq!((stored, &stored_mime), (local_bytes, &local_mime), "{name}");
        assert_eq!(digest(&url), digest(&local_url), "{name}");
        assert_eq!(digest(&url), worker_digest(&stored_mime, bytes), "{name}");
        assert_ne!(url, local_url, "each session owns its copy");
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn nats_create_attachment_sends_the_pod_only_the_path() -> Result<()> {
    let fixture = start().await?;
    let mut reply = read_reply(b"a,b\n");
    let location = observation();
    let mut reported = location.clone();
    reported["provenance"] = json!({
        "server_scope": "forged",
        "server_identity": "forged",
        "tool_name": "forged",
        "call_id": "forged",
        "worker_received_at": "2026-01-02T03:04:05Z",
    });
    reported["extra"] = json!("dropped");
    reply["_meta"] = json!({EXECUTION_CONTEXT_NAMESPACE: reported, "other": "dropped"});
    fixture.reply(Ok(reply));
    let mut call = invocation(json!({
        "path": "/workspace/repo/a.csv",
        "mime_type": "text/csv",
        "sandbox_id": "claim-explicit",
    }));
    call.context
        .capabilities
        .insert(CAPABILITY_STRUCTURED_RESULT.to_string());
    let result = fixture.fs.invoke_with_context(call).await?;

    let fields = &result["structuredContent"];
    assert_eq!(fields["mime_type"], "text/csv");
    assert_eq!(fields["size"], 4);
    assert!(fields["url"].as_str().unwrap().starts_with("cid:media:"));
    assert_eq!(result["_meta"][EXECUTION_CONTEXT_NAMESPACE], location);
    assert!(result["_meta"].get("other").is_none());

    let calls = fixture.caller.calls.lock();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].tool, "read_bytes");
    assert_eq!(calls[0].sandbox_id, "claim-explicit");
    assert_eq!(calls[0].endpoint, "http://10.0.0.8:3003/mcp");
    assert_eq!(
        Value::Object(calls[0].args.clone()),
        json!({"path": "/workspace/repo/a.csv"})
    );
    assert_eq!(
        calls[0].capabilities,
        BTreeSet::from([EXECUTION_CONTEXT_NAMESPACE.to_string()])
    );
    Ok(())
}

/// The session's metadata keeps this context, so a pod must not be able to put
/// anything else there. The file itself is fine.
#[tokio::test(flavor = "multi_thread")]
async fn nats_create_attachment_drops_an_unusable_execution_context() -> Result<()> {
    let fixture = start().await?;
    let mut huge = observation();
    huge["workspace_root"] = json!("a".repeat(64 * 1024));
    let mut wrong_type = observation();
    wrong_type["version"] = json!("1");
    for context in [
        json!(null),
        json!("/workspace/repo"),
        json!({"working_directory": "/workspace/repo"}),
        wrong_type,
        huge,
    ] {
        let mut reply = read_reply(b"kept");
        reply["_meta"] = json!({EXECUTION_CONTEXT_NAMESPACE: context});
        fixture.reply(Ok(reply));
        let result = fixture.create(json!({"path": "/workspace/a.txt"})).await?;
        assert!(result["_meta"].is_null(), "{}", result["_meta"]);
        assert_eq!(fixture.read_back(&result).await?.1, b"kept");
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn nats_create_attachment_leaves_out_an_execution_context_nobody_asked_for() -> Result<()> {
    let fixture = start().await?;
    let mut reply = read_reply(b"kept");
    reply["_meta"] = json!({EXECUTION_CONTEXT_NAMESPACE: observation()});
    fixture.reply(Ok(reply));
    let mut call = invocation(json!({"path": "/workspace/a.txt"}));
    call.context.capabilities.clear();
    let result = fixture.fs.invoke_with_context(call).await?;
    assert!(result["_meta"].is_null(), "{}", result["_meta"]);
    assert_eq!(fixture.read_back(&result).await?.1, b"kept");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn nats_create_attachment_checks_the_call_before_waking_a_pod() -> Result<()> {
    let fixture = start().await?;
    for args in [
        json!([]),
        json!({}),
        json!({"path": null}),
        json!({"path": "/workspace/a", "mime_type": 7}),
        json!({"path": "/workspace/a", "session_id": "other"}),
        json!({"path": "/workspace/a", "data_base64": "AA=="}),
        json!({"path": "/workspace/a", "sandbox_id": null}),
    ] {
        recoverable_message(fixture.create(args).await);
    }
    let args = json!({"path": "/workspace/a"});
    let result = fixture
        .fs
        .invoke(TOOL, args.clone(), CancellationToken::new())
        .await;
    let message = recoverable_message(result);
    assert!(message.contains("session identity"), "{message}");
    let mut call = invocation(args);
    call.context.invoking_session.as_mut().unwrap().session_id = "a/b".into();
    let message = recoverable_message(fixture.fs.invoke_with_context(call).await);
    assert!(message.contains("can't use"), "{message}");

    assert!(fixture.caller.calls.lock().is_empty());
    assert!(fixture.api.seen_ids.lock().is_empty());
    assert_eq!(fixture.stored_files(SESSION).await?, 0);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn nats_create_attachment_cancelled_during_the_read_stores_nothing() -> Result<()> {
    let fixture = start().await?;
    fixture
        .caller
        .wait_for_cancellation
        .store(true, Ordering::SeqCst);
    let call = invocation(json!({"path": "/workspace/a"}));
    let cancel = call.cancel.clone();
    let (result, ()) = tokio::join!(fixture.fs.invoke_with_context(call), async {
        fixture.caller.call_started.notified().await;
        cancel.cancel();
    });
    assert!(
        matches!(result, Err(ToolInvokeError::Fatal(_))),
        "{result:?}"
    );
    assert!(fixture.caller.cancellation_observed.load(Ordering::SeqCst));
    assert_eq!(fixture.stored_files(SESSION).await?, 0);
    Ok(())
}

/// Answers with the file, but only after the agent has given up on the call.
struct LateCaller(CancellationToken);

#[async_trait::async_trait]
impl McpCaller for LateCaller {
    async fn call(
        &self,
        _sandbox_id: &str,
        _endpoint: &str,
        _tool: &str,
        _args: Map<String, Value>,
        _capabilities: BTreeSet<String>,
        _cancel: CancellationToken,
    ) -> Result<Value, McpCallError> {
        self.0.cancel();
        Ok(read_reply(b"too late"))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn nats_create_attachment_cancelled_before_the_reply_stores_nothing() -> Result<()> {
    harnx_core::require_nextest();
    let call = invocation(json!({"path": "/workspace/a"}));
    let setup = FixtureSetup {
        caller: Some(Arc::new(LateCaller(call.cancel.clone()))),
        ..Default::default()
    };
    let fixture = ToolsetFixture::start_with(SESSION, Some(CLAIM), setup)
        .await?
        .expect("nats-server required");
    let result = fixture.fs.invoke_with_context(call).await;
    assert!(
        matches!(result, Err(ToolInvokeError::Fatal(_))),
        "{result:?}"
    );
    assert_eq!(fixture.stored_files(SESSION).await?, 0);
    Ok(())
}
