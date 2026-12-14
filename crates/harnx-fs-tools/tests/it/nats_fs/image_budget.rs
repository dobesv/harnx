//! Strict image caps include real native execution-context attestation.
use super::*;
use async_trait::async_trait;
use harnx_core::execution_context::{ExecutionContextObservation, EXECUTION_CONTEXT_NAMESPACE};
use harnx_toolset::{
    ToolInvocation, ToolInvokeError, ToolSpec, Toolset, CAPABILITY_STRUCTURED_RESULT,
};
use tokio_util::sync::CancellationToken;

const RECEIVED_AT: &str = "2026-12-11T00:00:00.123456Z";

struct StableObservation(FsToolset);

#[async_trait]
impl Toolset for StableObservation {
    fn name(&self) -> &str {
        self.0.name()
    }

    fn tools(&self) -> Vec<ToolSpec> {
        self.0.tools()
    }

    async fn invoke(
        &self,
        tool: &str,
        args: Value,
        cancel: CancellationToken,
    ) -> Result<Value, ToolInvokeError> {
        self.0.invoke(tool, args, cancel).await
    }

    async fn invoke_with_context(
        &self,
        invocation: ToolInvocation,
    ) -> Result<Value, ToolInvokeError> {
        let mut result = self.0.invoke_with_context(invocation).await?;
        // Only clock precision is fixed; path observation and attestation stay real.
        result["_meta"][EXECUTION_CONTEXT_NAMESPACE]["observed_at"] = json!("2026-12-11T00:00:00Z");
        Ok(result)
    }
}

struct NativeFs {
    _broker: NatsServerHandle,
    client: async_nats::Client,
    scope: ServerScope,
    task: tokio::task::JoinHandle<Result<()>>,
}

impl NativeFs {
    async fn new(allowlist: ResolvedAllowlist) -> Self {
        let broker = spawn_nats_server()
            .await
            .unwrap()
            .expect("nats-server required for native image budget coverage");
        let client = async_nats::ConnectOptions::new()
            .token(TOKEN.to_string())
            .request_timeout(Some(Duration::from_secs(90)))
            .connect(&broker.url)
            .await
            .unwrap();
        let scope = ServerScope::new();
        let server_scope = scope.clone();
        let url = broker.url.clone();
        let task = tokio::spawn(async move {
            serve_over_nats(
                StableObservation(FsToolset::new(allowlist)),
                server_scope,
                &url,
                TOKEN,
            )
            .await
        });
        Self {
            _broker: broker,
            client,
            scope,
            task,
        }
    }

    async fn read(&self, call_id: &str, args: Value, script: bool, observe: bool) -> Value {
        let mut capabilities = std::collections::BTreeSet::new();
        if observe {
            capabilities.insert(EXECUTION_CONTEXT_NAMESPACE.to_owned());
        }
        if script {
            capabilities.insert(CAPABILITY_STRUCTURED_RESULT.to_owned());
        }
        let request = ToolRequest {
            user_id: None,
            input_responses: None,
            request_state: None,
            run_context: None,
            replay: None,
            operation_id: call_id.into(),
            call_id: call_id.into(),
            tool: "read".into(),
            args,
            parent_session_id: Some("image-budget-test".into()),
            parent_agent: None,
            parent_local_session_id: None,
            tool_call_id: Some(call_id.into()),
            capabilities,
            tool_round: None,
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
        let message = loop {
            match self
                .client
                .request_with_headers(
                    self.scope.tool_subject("____fs", "read"),
                    request_headers(call_id, call_id),
                    serde_json::to_vec(&request).unwrap().into(),
                )
                .await
            {
                Ok(message) => break message,
                Err(error) if error.kind() == async_nats::RequestErrorKind::NoResponders => {
                    assert!(
                        tokio::time::Instant::now() < deadline,
                        "native server did not register: {error}"
                    );
                    assert!(!self.task.is_finished(), "native server stopped");
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(error) => panic!("native image request failed: {error}"),
            }
        };
        let result = serde_json::from_slice::<ToolReply>(&message.payload)
            .unwrap()
            .result
            .unwrap();
        assert!(
            result["_meta"].get("harnx:delivery_budget").is_none(),
            "private budget leaked: {result}"
        );
        result
    }
}

impl Drop for NativeFs {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn assert_image(result: &Value) {
    assert_ne!(result["isError"], true, "{result}");
    assert_eq!(result["content"][0]["type"], "image", "{result}");
    assert_eq!(result["content"][0]["mimeType"], "image/png");
}

fn assert_overflow(result: &Value, cap: usize) {
    assert_eq!(
        result["isError"], true,
        "one-byte-over image escaped: {result}"
    );
    let text = result["content"][0]["text"].as_str().unwrap();
    for expected in [
        "selected image response exceeds byte budget".to_owned(),
        format!("max_output_bytes={cap}"),
        format!("effective budget={cap}"),
    ] {
        assert!(text.contains(&expected), "missing {expected}: {text}");
    }
    assert!(result["content"]
        .as_array()
        .unwrap()
        .iter()
        .all(|block| block["type"] != "image"));
}

fn assert_context(result: &Value, server: &NativeFs, directory: &Path, call_id: &str) {
    let context = &result["_meta"][EXECUTION_CONTEXT_NAMESPACE];
    let observation: ExecutionContextObservation = serde_json::from_value(context.clone()).unwrap();
    observation.validate().unwrap();
    assert_eq!(context["workspace_root"], directory.to_str().unwrap());
    assert_eq!(context["working_directory"], directory.to_str().unwrap());
    assert_eq!(context["observed_at"], "2026-12-11T00:00:00Z");
    assert_eq!(context["provenance"]["server_identity"], "____fs");
    assert_eq!(context["provenance"]["server_scope"], server.scope.as_str());
    assert_eq!(context["provenance"]["tool_name"], "read");
    assert_eq!(context["provenance"]["call_id"], call_id);
    assert_eq!(context["provenance"]["worker_received_at"], RECEIVED_AT);
}

async fn exact_native_image_budget(script: bool) {
    // Microsecond provenance exercises Darwin's timestamp width without a live clock race.
    harnx_toolset_server::test_support::set_provenance_time(
        std::time::UNIX_EPOCH + Duration::new(1_796_947_200, 123_456_000),
    );
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let path = root.join("image-é.png");
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
    use base64::Engine as _;
    std::fs::write(
        &path,
        base64::engine::general_purpose::STANDARD
            .decode(png)
            .unwrap(),
    )
    .unwrap();
    let mut allowlist = ResolvedAllowlist::new();
    allowlist.insert_rwx(&root);
    let local = FsServer::new(allowlist.clone());
    let server = NativeFs::new(allowlist).await;
    let args = |cap| json!({"path":path,"on_overflow":"error","max_output_bytes":cap});
    let initial = server.read("size", args(8192), script, true).await;
    assert_image(&initial);
    assert_eq!(initial["content"][0]["data"], png);
    assert_context(&initial, &server, &root, "size");
    let cap = serde_json::to_vec(&initial).unwrap().len();
    // Distinct equal-width IDs force fresh journal invocations without changing envelope size.
    let fit = server.read("fits", args(cap), script, true).await;
    assert_image(&fit);
    assert_context(&fit, &server, &root, "fits");
    assert_eq!(serde_json::to_vec(&fit).unwrap().len(), cap);
    let mut expected = initial.clone();
    expected["_meta"][EXECUTION_CONTEXT_NAMESPACE]["provenance"]["call_id"] = json!("fits");
    assert_eq!(fit, expected);
    let over = server.read("over", args(cap - 1), script, true).await;
    assert_overflow(&over, cap - 1);
    assert_context(&over, &server, &root, "over");

    // Without the capability, stripping observation restores the local envelope and cap.
    let bare = server.read("bare", args(8192), script, false).await;
    assert_image(&bare);
    assert!(bare.get("_meta").is_none(), "{bare}");
    let bare_cap = serde_json::to_vec(&bare).unwrap().len();
    assert!(bare_cap < cap);
    let bare_fit = server.read("bfit", args(bare_cap), script, false).await;
    assert_eq!(bare_fit, bare);
    let bare_over = server.read("bovr", args(bare_cap - 1), script, false).await;
    assert_overflow(&bare_over, bare_cap - 1);
    assert!(bare_over.get("_meta").is_none(), "{bare_over}");

    let style = if script {
        ResultStyle::Script
    } else {
        ResultStyle::Model
    };
    for (limit, failed) in [(bare_cap, false), (bare_cap - 1, true)] {
        let direct = local
            .read_file_impl(serde_json::from_value(args(limit)).unwrap(), style)
            .await
            .unwrap();
        let direct = serde_json::to_value(direct).unwrap();
        if failed {
            assert_overflow(&direct, limit);
        } else {
            assert_eq!(direct, bare);
        }
    }

    // Ordinary image modes still ignore the text-output cap, even with attestation.
    for (call_id, mode) in [
        ("dflt", None),
        ("auto", Some("auto")),
        ("head", Some("head_tail")),
        ("outl", Some("outline")),
    ] {
        let result = server
            .read(
                call_id,
                json!({"path":path,"max_output_bytes":1,"on_overflow":mode}),
                script,
                true,
            )
            .await;
        assert_image(&result);
        assert_context(&result, &server, &root, call_id);
        assert!(serde_json::to_vec(&result).unwrap().len() > 1);
    }
}

#[tokio::test]
async fn model_image_exact_fit_and_one_byte_over_at_final_native_dispatch() {
    exact_native_image_budget(false).await;
}

#[tokio::test]
async fn script_image_exact_fit_and_one_byte_over_at_final_native_dispatch() {
    exact_native_image_budget(true).await;
}
