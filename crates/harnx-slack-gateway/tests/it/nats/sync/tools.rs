// SPDX-License-Identifier: MIT OR Apache-2.0

//! A tool server whose tools do what a test tells them to.

use super::super::inbox::support::{until, Broker};
use harnx_core::instance::{ServerScope, HARNX_SERVER_SCOPE};
use harnx_nats_common::connect::NatsConnection;
use harnx_runtime::config::{HARNX_NATS_TOKEN_ENV, HARNX_NATS_URL_ENV};
use harnx_toolset::{
    server_identity_token, ToolInputRequired, ToolInvocation, ToolInvokeError, ToolSpec, Toolset,
};
use harnx_toolset_server::{registration_key, serve_with_client, TOOL_REGISTRY_BUCKET};
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::sync::Semaphore;
use tokio_util::{sync::CancellationToken, task::AbortOnDropHandle};

const SERVER: &str = "fixture";

/// Ends when the test says so.
pub const SLOW: &str = "fixture_slow_tool";
pub const FAILING: &str = "fixture_failing_tool";
/// Asks a person before it does anything.
pub const ASKING: &str = "fixture_asking_tool";

/// What the tools return. Nobody may see it in Slack.
pub const RESULT: &str = "a private result";
pub const FAILURE: &str = "a private failure";

#[derive(Default)]
pub struct Tools {
    begun: AtomicUsize,
    steps: Steps,
}

struct Steps(Semaphore);

impl Default for Steps {
    fn default() -> Self {
        Self(Semaphore::new(0))
    }
}

impl Tools {
    /// Let a slow tool end.
    pub fn go(&self) {
        self.steps.0.add_permits(1);
    }

    /// Wait until this many slow tools have begun.
    pub async fn wait_for(&self, count: usize) {
        until("a slow tool runs", async || {
            self.begun.load(Ordering::SeqCst) >= count
        })
        .await;
    }

    async fn run(&self, tool: &str) -> Result<Value, ToolInvokeError> {
        match tool {
            "failing_tool" => return Err(ToolInvokeError::Recoverable(FAILURE.into())),
            "slow_tool" => {
                self.begun.fetch_add(1, Ordering::SeqCst);
                let step = self.steps.0.acquire();
                let step = tokio::time::timeout(Duration::from_secs(120), step).await;
                step.expect("the test forgot the tool").unwrap().forget();
            }
            _ => {}
        }
        Ok(json!({ "content": [{ "type": "text", "text": RESULT }] }))
    }
}

/// Offer the tools to the workers that this process starts from now on.
pub async fn serve(tools: &Arc<Tools>, broker: &Broker) -> AbortOnDropHandle<anyhow::Result<()>> {
    let scope = ServerScope::new();
    std::env::set_var(HARNX_SERVER_SCOPE, scope.as_str());
    // Without a broker in its environment a worker looks for no tools.
    std::env::set_var(HARNX_NATS_URL_ENV, broker.server.url());
    std::env::set_var(HARNX_NATS_TOKEN_ENV, "unused");
    let connection = NatsConnection {
        client: broker.js.client(),
        replicas: 1,
    };
    let serving = serve_with_client(tools.clone(), scope.clone(), connection);
    let server = AbortOnDropHandle::new(tokio::spawn(serving));
    let key = registration_key(&scope, &server_identity_token(None, "", SERVER));
    until("the tools are offered", async || {
        let Ok(offers) = broker.js.get_key_value(TOOL_REGISTRY_BUCKET).await else {
            return false;
        };
        offers.get(&key).await.unwrap().is_some()
    })
    .await;
    server
}

fn tool(name: &str) -> ToolSpec {
    ToolSpec {
        name: name.into(),
        description: "A tool for tests".into(),
        input_schema: json!({ "type": "object" }),
        cancellation_guarantee: Default::default(),
        idempotent_hint: true,
        read_only_hint: true,
        timeout_secs: None,
        meta: None,
    }
}

#[async_trait::async_trait]
impl Toolset for Tools {
    fn name(&self) -> &str {
        SERVER
    }

    fn tools(&self) -> Vec<ToolSpec> {
        vec![
            tool("slow_tool").with_call_template("Slowly: {{ args.what }}"),
            tool("failing_tool"),
            tool("asking_tool").with_input_required(),
        ]
    }

    async fn invoke(
        &self,
        tool: &str,
        _: Value,
        cancel: CancellationToken,
    ) -> Result<Value, ToolInvokeError> {
        let run = cancel.run_until_cancelled(self.run(tool)).await;
        run.unwrap_or_else(|| Err(ToolInvokeError::Recoverable("cancelled".into())))
    }

    async fn invoke_with_context(&self, call: ToolInvocation) -> Result<Value, ToolInvokeError> {
        if call.tool == "asking_tool" && call.context.input_responses.is_empty() {
            let question = ToolInputRequired::confirm("ask", "May I?", json!({}));
            return Err(ToolInvokeError::InputRequired(Box::new(question)));
        }
        self.invoke(&call.tool, call.args, call.cancel).await
    }
}
