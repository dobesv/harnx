//! Strict budgets include the metadata native dispatch adds after Bash returns.
use async_trait::async_trait;
use harnx_bash_tools::BashToolset;
use harnx_core::{execution_context::EXECUTION_CONTEXT_NAMESPACE, instance::ServerScope};
use harnx_nats_common::connect::NatsConnection;
use harnx_toolset::{
    ToolInvocation, ToolInvokeError, ToolReply, ToolRequest, ToolSpec, Toolset,
    CAPABILITY_STRUCTURED_RESULT, HDR_CALL_ID, HDR_IDEMPOTENCY_KEY,
};
use harnx_toolset_server::{serve_with_shutdown, ServeLifecycle};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

struct StableObservation(BashToolset);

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
        // Freeze only the observation clock's variable fractional precision.
        // Real directory observation and dispatch provenance still take place.
        result["_meta"][EXECUTION_CONTEXT_NAMESPACE]["observed_at"] = json!("2026-12-11T00:00:00Z");
        Ok(result)
    }
}

struct NativeBash {
    _broker: harnx_test_bins::NatsServerHandle,
    client: async_nats::Client,
    scope: ServerScope,
    shutdown: CancellationToken,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl NativeBash {
    async fn new(toolset: BashToolset) -> Self {
        let broker = harnx_test_bins::spawn_nats_server()
            .await
            .unwrap()
            .expect("nats-server required");
        let client = async_nats::ConnectOptions::new()
            .request_timeout(Some(Duration::from_secs(90)))
            .connect(broker.url())
            .await
            .unwrap();
        let scope = ServerScope::new();
        let shutdown = CancellationToken::new();
        let task = tokio::spawn(serve_with_shutdown(
            Arc::new(StableObservation(toolset)),
            scope.clone(),
            NatsConnection {
                client: client.clone(),
                replicas: 1,
            },
            ServeLifecycle::new(shutdown.clone(), None),
        ));
        Self {
            _broker: broker,
            client,
            scope,
            shutdown,
            task,
        }
    }

    async fn exec(
        &self,
        directory: &std::path::Path,
        call_id: &str,
        cap: usize,
        script: bool,
    ) -> Value {
        let mut capabilities =
            std::collections::BTreeSet::from([EXECUTION_CONTEXT_NAMESPACE.to_owned()]);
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
            tool: "exec".into(),
            args: json!({"command":"echo once >> runs; printf '\"é\\\\\\n'; exit 7", "working_dir":directory,
                "on_overflow":"error", "max_output_bytes":cap, "diff":"none"}),
            parent_session_id: Some("budget-test".into()),
            parent_agent: None,
            parent_local_session_id: None,
            tool_call_id: Some(call_id.into()),
            capabilities,
            tool_round: None,
        };
        let mut headers = async_nats::HeaderMap::new();
        headers.insert(HDR_CALL_ID, call_id);
        headers.insert(HDR_IDEMPOTENCY_KEY, call_id);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
        let message = loop {
            match self
                .client
                .request_with_headers(
                    self.scope.tool_subject("____bash", "exec"),
                    headers.clone(),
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
                    assert!(
                        !self.task.is_finished(),
                        "native server stopped before registration"
                    );
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(error) => panic!("native exec request failed: {error}"),
            }
        };
        serde_json::from_slice::<ToolReply>(&message.payload)
            .unwrap()
            .result
            .unwrap()
    }
}

impl Drop for NativeBash {
    fn drop(&mut self) {
        self.shutdown.cancel();
        self.task.abort();
    }
}

fn text(result: &Value) -> String {
    result["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|block| block["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

async fn exact_native_budget(script: bool) {
    // Dispatch must add real attestation before measuring; only its clock is fixed.
    // Microsecond precision also exercises the encoding used by Darwin clocks.
    const RECEIVED_AT: &str = "2026-12-11T00:00:00.123456Z";
    harnx_toolset_server::test_support::set_provenance_time(
        RECEIVED_AT
            .parse::<chrono::DateTime<chrono::Utc>>()
            .unwrap()
            .into(),
    );
    let directory = tempfile::tempdir().unwrap();
    let toolset = super::script_results::toolset_in(directory.path()).await;
    let server = NativeBash::new(toolset).await;
    let initial = server.exec(directory.path(), "size", 8192, script).await;
    assert_ne!(initial["isError"], true, "{initial}");
    let context = &initial["_meta"][EXECUTION_CONTEXT_NAMESPACE];
    assert_eq!(
        context["working_directory"],
        directory.path().canonicalize().unwrap().to_str().unwrap()
    );
    assert_eq!(context["provenance"]["server_identity"], "____bash");
    assert_eq!(context["provenance"]["call_id"], "size");
    assert!(
        initial["_meta"].get("harnx:delivery_budget").is_none(),
        "private budget leaked: {initial}"
    );
    assert_eq!(context["provenance"]["server_scope"], server.scope.as_str());
    assert_eq!(context["provenance"]["tool_name"], "exec");
    assert_eq!(context["provenance"]["worker_received_at"], RECEIVED_AT);
    // Fresh equal-width identities keep journal replay out of both boundaries.
    // Measure the delivered envelope, not a synthetic timestamp or handler result.
    let cap = serde_json::to_vec(&initial).unwrap().len();
    let fit = server.exec(directory.path(), "fits", cap, script).await;
    assert_ne!(fit["isError"], true, "{fit}");
    assert_eq!(
        fit["_meta"][EXECUTION_CONTEXT_NAMESPACE]["provenance"]["call_id"],
        "fits"
    );
    assert_eq!(serde_json::to_vec(&fit).unwrap().len(), cap, "{fit}");
    let over = server.exec(directory.path(), "over", cap - 1, script).await;
    assert_eq!(
        over["isError"], true,
        "one-byte-over final report escaped: {over}"
    );
    let diagnostic = text(&over);
    for expected in [
        "status: exited",
        "exit_code: 7",
        "execution_id: exec-",
        "read_exec_log",
        "Do not blindly rerun",
    ] {
        assert!(
            diagnostic.contains(expected),
            "missing {expected}: {diagnostic}"
        );
    }
    assert_eq!(
        over["_meta"][EXECUTION_CONTEXT_NAMESPACE]["provenance"]["call_id"],
        "over"
    );
    assert_eq!(
        std::fs::read_to_string(directory.path().join("runs")).unwrap(),
        "once\nonce\nonce\n"
    );
}

#[tokio::test]
async fn model_exact_fit_and_one_byte_over_at_final_native_dispatch() {
    exact_native_budget(false).await;
}

#[tokio::test]
async fn script_exact_fit_and_one_byte_over_at_final_native_dispatch() {
    exact_native_budget(true).await;
}
