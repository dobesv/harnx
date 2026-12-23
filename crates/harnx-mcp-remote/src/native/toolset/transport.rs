//! Upstream MCP calls, MRTR mapping and cooperative cancellation.

use crate::message_patches::MessagePatches;
use harnx_toolset::{ToolInvocation, ToolInvokeError};
use harnx_toolset_server::mrtr;
use serde_json::Value;

use super::json_redaction::redact_value;

fn call_params(
    invocation: &ToolInvocation,
) -> Result<rmcp::model::CallToolRequestParams, ToolInvokeError> {
    let arguments = match &invocation.args {
        Value::Object(arguments) => Some(arguments.clone()),
        Value::Null => None,
        _ => {
            return Err(ToolInvokeError::Recoverable(
                "MCP tool arguments must be a JSON object or null".into(),
            ))
        }
    };
    let mut params = rmcp::model::CallToolRequestParams::new(invocation.tool.clone());
    if let Some(arguments) = arguments {
        params = params.with_arguments(arguments);
    }
    if !invocation.context.input_responses.is_empty() {
        params.input_responses = Some(harnx_toolset_server::mrtr::responses_to_mrtr(
            &invocation.context.input_responses,
        ));
    }
    if !invocation.context.request_state.is_null() {
        params.request_state = mrtr::request_state_from_value(&invocation.context.request_state)
            .map_err(ToolInvokeError::Recoverable)?;
    }
    // The structured-result request rides in `_meta` beside the arguments, the
    // bridge's pattern: present only when the caller asked, so an upstream
    // that keys on it serves model-style results by default.
    if invocation.context.wants_structured_result() {
        params.meta.get_or_insert_default().insert(
            harnx_toolset::CAPABILITY_STRUCTURED_RESULT.to_owned(),
            Value::Bool(true),
        );
    }
    harnx_telemetry::propagate::inject_current_into_mcp(&mut params);
    Ok(params)
}

/// Why an upstream `tools/call` produced no tool result.
pub(crate) enum CallFailure {
    /// An rmcp service error, kept unflattened so callers can classify
    /// session loss before turning it into text.
    Service(rmcp::service::ServiceError),
    /// The response channel closed before the upstream answered.
    Exited,
    /// Already a harnx tool error: invalid arguments, cancellation, an MRTR
    /// challenge or an unexpected response. A challenge is still as the
    /// upstream wrote it, so each caller sanitizes it for its credential mode.
    Tool(ToolInvokeError),
    /// An MRTR input request harnx can't turn into a challenge. The text
    /// quotes upstream-controlled data (request keys, decode errors), so
    /// each caller sanitizes it for its credential mode.
    UnusableInputRequest(String),
}

/// Dispatch one upstream `tools/call`, mirroring the bridge's MRTR handling:
/// responses and state ride beside the arguments, an upstream
/// `input_required` becomes a harnx challenge, and cancellation is
/// cooperative. Upstream-sourced text (JSON-RPC errors, tool result
/// content, challenge text) is redacted against the in-use credential first;
/// a challenge that can't be redacted safely is withheld (see
/// [`crate::challenge`]).
///
/// `--tool-call-patch` rewrites the finished params (MRTR fields, `_meta`
/// and trace context included) right before the send; a failure stops the
/// call before it reaches the upstream. `--tool-result-patch` applies only to
/// completed results, never to MRTR challenges or protocol errors.
pub(super) async fn call_upstream(
    invocation: &ToolInvocation,
    client: &crate::native::pool::PoolClient,
    patches: &MessagePatches,
    server_name: &str,
) -> Result<Value, ToolInvokeError> {
    match dispatch_call(invocation, &client.peer, patches, server_name).await {
        Ok(result) => patched_result(result, client.auth(), patches, server_name),
        Err(CallFailure::Service(error)) => Err(upstream_error(error, client)),
        Err(CallFailure::Exited) => Err(ToolInvokeError::Fatal(
            "remote MCP server exited during call".into(),
        )),
        Err(CallFailure::Tool(ToolInvokeError::InputRequired(challenge))) => {
            Err(crate::challenge::forward(challenge, client.auth()))
        }
        Err(CallFailure::Tool(error)) => Err(error),
        Err(CallFailure::UnusableInputRequest(text)) => Err(ToolInvokeError::Recoverable(
            client.redact(&text).into_owned(),
        )),
    }
}

/// The principal-free part of an upstream call: build the params, send them
/// cancellably, and map MRTR `input_required` to a harnx challenge. Native
/// mode and shared NATS mode both dispatch through here, so both apply
/// `--tool-call-patch` to the finished params.
pub(crate) async fn dispatch_call(
    invocation: &ToolInvocation,
    peer: &rmcp::service::Peer<rmcp::service::RoleClient>,
    patches: &MessagePatches,
    server_name: &str,
) -> Result<rmcp::model::CallToolResult, CallFailure> {
    let params = patches
        .tool_call(call_params(invocation).map_err(CallFailure::Tool)?)
        .map_err(|error| {
            CallFailure::Tool(patch_failure(server_name, "tool call not sent", error))
        })?;
    if invocation.cancel.is_cancelled() {
        return Err(CallFailure::Tool(ToolInvokeError::Recoverable(
            "call cancelled".into(),
        )));
    }
    let mut request = peer
        .send_cancellable_request(
            rmcp::model::ClientRequest::CallToolRequest(rmcp::model::CallToolRequest::new(params)),
            rmcp::service::PeerRequestOptions::no_options(),
        )
        .await
        .map_err(CallFailure::Service)?;
    let result = tokio::select! {
        biased;
        _ = invocation.cancel.cancelled() => {
            harnx_toolset::cleanup::unconfirmed("MCP cancellation notified best-effort; remote shutdown not confirmed");
            request.rx.close();
            let _ = tokio::time::timeout(
                std::time::Duration::from_millis(250),
                request.cancel(Some("invocation cancelled".into())),
            )
            .await;
            return Err(CallFailure::Tool(ToolInvokeError::Recoverable("invocation cancelled".into())));
        }
        result = &mut request.rx => result
            .map_err(|_| CallFailure::Exited)
            .and_then(|result| result.map_err(CallFailure::Service))?,
    };
    match result {
        rmcp::model::ServerResult::CallToolResult(result) => Ok(result),
        rmcp::model::ServerResult::InputRequiredResult(input_required) => Err(
            harnx_toolset_server::mrtr::challenge_from_mrtr(&input_required)
                .map(|challenge| {
                    CallFailure::Tool(ToolInvokeError::InputRequired(Box::new(challenge)))
                })
                .unwrap_or_else(CallFailure::UnusableInputRequest),
        ),
        _ => Err(CallFailure::Tool(ToolInvokeError::Recoverable(
            "unexpected MCP response for tools/call".into(),
        ))),
    }
}

/// Serialize a completed result, running `--tool-result-patch` on its
/// already-redacted JSON so the patch never sees the in-use credential. The
/// patched result is redacted again on the way out.
pub(crate) fn patched_result(
    result: rmcp::model::CallToolResult,
    auth: &dyn crate::UpstreamAuth,
    patches: &MessagePatches,
    server_name: &str,
) -> Result<Value, ToolInvokeError> {
    if !patches.has_tool_result_patch() {
        return serialize_result(result, auth);
    }
    let redacted = serialize_result(result, auth)?;
    let patched = patches
        .tool_result_value(redacted)
        .map_err(|error| patch_failure(server_name, "upstream tool result rejected", error))?;
    serialize_result(patched, auth)
}

/// Recoverable error for a failed message patch, also logged. The patch
/// error names the flag, stage and failure kind only, never message content.
/// The log names the configured server, not the requested tool, which is a
/// per-user upstream name.
fn patch_failure(
    server_name: &str,
    context: &str,
    error: crate::message_patches::MessagePatchError,
) -> ToolInvokeError {
    let message = format!("{context}: {error}");
    log::warn!("MCP server '{server_name}': {message}");
    ToolInvokeError::Recoverable(message)
}

/// Serialize one upstream tool result, redacting the in-use credential from
/// every string and from keys in `structuredContent` and `_meta` on the way
/// out ([`redact_value`]).
pub(crate) fn serialize_result(
    result: rmcp::model::CallToolResult,
    auth: &dyn crate::UpstreamAuth,
) -> Result<Value, ToolInvokeError> {
    let mut value = serde_json::to_value(result)
        .map_err(|_| ToolInvokeError::Recoverable("MCP tool result is not serializable".into()))?;
    redact_value(&mut value, auth);
    Ok(value)
}

/// Map upstream service errors to recoverable tool errors. The text is
/// provider-sourced, so the in-use credential is redacted before it can
/// reach a tool result or the journal.
fn upstream_error(
    error: rmcp::service::ServiceError,
    client: &crate::native::pool::PoolClient,
) -> ToolInvokeError {
    ToolInvokeError::Recoverable(format!(
        "upstream call failed: {}",
        client.redact(&error.to_string())
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use harnx_toolset::{ToolInvocation, ToolInvocationContext};
    use opentelemetry::global;
    use opentelemetry::trace::TracerProvider as _;
    use opentelemetry_sdk::propagation::TraceContextPropagator;
    use opentelemetry_sdk::trace::SdkTracerProvider;
    use rmcp::model::RequestParamsMeta as _;
    use serde_json::json;
    use tokio_util::sync::CancellationToken;
    use tracing_subscriber::layer::SubscriberExt as _;

    fn invocation(capabilities: &[&str]) -> ToolInvocation {
        ToolInvocation {
            tool: "search".into(),
            args: json!({ "q": "needle" }),
            context: ToolInvocationContext {
                capabilities: capabilities.iter().map(|name| name.to_string()).collect(),
                ..Default::default()
            },
            cancel: CancellationToken::new(),
        }
    }

    #[test]
    fn structured_result_capability_is_forwarded_when_requested() {
        harnx_core::require_nextest();
        let key = harnx_toolset::CAPABILITY_STRUCTURED_RESULT;
        let params = call_params(&invocation(&[key])).expect("params");
        assert_eq!(params.name, "search");
        let meta = params.meta.as_ref().expect("request _meta");
        assert_eq!(meta.get(key), Some(&Value::Bool(true)));
    }

    #[test]
    fn structured_result_capability_is_omitted_when_not_requested() {
        harnx_core::require_nextest();
        let key = harnx_toolset::CAPABILITY_STRUCTURED_RESULT;
        let params = call_params(&invocation(&[])).expect("params");
        let present = params
            .meta
            .as_ref()
            .is_some_and(|meta| meta.get(key).is_some());
        assert!(!present, "capability must not be sent unasked: {params:?}");
    }

    const SECRET: &str = "native-mrtr-secret-6b1e";

    async fn fake_client(
        response: rmcp::model::InputRequiredResult,
    ) -> (
        crate::native::upstream_connector::UpstreamConnection,
        crate::native::pool::PoolClient,
    ) {
        let connection = crate::fake_mrtr_upstream::connect(response).await;
        let auth = crate::native::upstream_auth::StaticHeaderAuth::new(
            Some(SECRET),
            std::collections::HashMap::new(),
        )
        .expect("valid bearer");
        let client =
            crate::native::pool::PoolClient::for_connection(&connection, std::sync::Arc::new(auth));
        (connection, client)
    }

    /// An input request harnx can't present comes back as a recoverable
    /// error quoting its upstream-chosen key; the in-use credential is
    /// redacted from that text on the real `call_upstream` path.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unusable_input_request_text_is_redacted() {
        harnx_core::require_nextest();
        let key = format!("sample-{SECRET}");
        let (_connection, client) =
            fake_client(crate::fake_mrtr_upstream::unusable_input_request(&key)).await;
        let error = call_upstream(
            &invocation(&[]),
            &client,
            &MessagePatches::default(),
            "remote",
        )
        .await
        .expect_err("an unusable input request fails the call");
        let ToolInvokeError::Recoverable(text) = error else {
            panic!("expected a recoverable error, got {error:?}");
        };
        assert!(text.contains("needs sampling"), "{text}");
        assert!(text.contains("sample-"), "{text}");
        assert!(!text.contains(SECRET), "{text}");
    }

    /// A presentable input request still becomes a harnx challenge.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn presentable_input_request_becomes_a_challenge() {
        harnx_core::require_nextest();
        let (_connection, client) =
            fake_client(crate::fake_mrtr_upstream::confirm_request("Proceed?")).await;
        let error = call_upstream(
            &invocation(&[]),
            &client,
            &MessagePatches::default(),
            "remote",
        )
        .await
        .expect_err("an input request is not a result");
        let ToolInvokeError::InputRequired(challenge) = error else {
            panic!("expected a challenge, got {error:?}");
        };
        assert_eq!(challenge.key, "confirm");
    }

    async fn call_failure(response: rmcp::model::InputRequiredResult) -> ToolInvokeError {
        let (_connection, client) = fake_client(response).await;
        call_upstream(
            &invocation(&[]),
            &client,
            &MessagePatches::default(),
            "remote",
        )
        .await
        .expect_err("an input request is not a result")
    }

    /// A challenge that quotes the in-use credential in its display text is
    /// still presented, without the credential.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn challenge_text_is_redacted() {
        harnx_core::require_nextest();
        let message = format!("Send {SECRET} again?");
        for response in [
            crate::fake_mrtr_upstream::confirm_request(&message),
            crate::fake_mrtr_upstream::form_request(&message),
        ] {
            let error = call_failure(response).await;
            let ToolInvokeError::InputRequired(challenge) = error else {
                panic!("expected a challenge, got {error:?}");
            };
            let text = serde_json::to_string(&challenge).expect("serializable");
            assert!(text.contains("Send "), "{text}");
            assert!(text.contains(" again?"), "{text}");
            assert!(!text.contains(SECRET), "{text}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn secret_free_challenge_is_forwarded_unchanged() {
        harnx_core::require_nextest();
        let link = harnx_toolset::ToolInputRequired::url(
            "login",
            "https://login.example/start?session=abc%20def",
            "Sign in",
            json!({ "step": 2 }),
        );
        for response in [
            crate::fake_mrtr_upstream::form_request("Which region?"),
            crate::fake_mrtr_upstream::harnx_challenge(&link),
        ] {
            let expected =
                harnx_toolset_server::mrtr::challenge_from_mrtr(&response).expect("presentable");
            let error = call_failure(response).await;
            let ToolInvokeError::InputRequired(challenge) = error else {
                panic!("expected a challenge, got {error:?}");
            };
            assert_eq!(
                serde_json::to_value(&challenge).expect("serializable"),
                serde_json::to_value(&expected).expect("serializable")
            );
        }
    }

    /// Redacting a link would break it, so the challenge is withheld.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn challenge_with_the_credential_in_its_link_is_withheld() {
        harnx_core::require_nextest();
        let link = harnx_toolset::ToolInputRequired::url(
            "login",
            format!("https://login.example/start?token={SECRET}"),
            "Sign in",
            Value::Null,
        );
        let error = call_failure(crate::fake_mrtr_upstream::harnx_challenge(&link)).await;
        let ToolInvokeError::Recoverable(text) = error else {
            panic!("expected a recoverable error, got {error:?}");
        };
        assert_eq!(text, crate::challenge::WITHHELD_CREDENTIAL_CHALLENGE);
    }

    #[test]
    fn structured_result_trace_context_stays_beside_the_capability() {
        harnx_core::require_nextest();
        global::set_text_map_propagator(TraceContextPropagator::new());
        let provider = SdkTracerProvider::builder().build();
        let tracer = provider.tracer("mcp-remote-structured-result-test");
        let subscriber =
            tracing_subscriber::registry().with(tracing_opentelemetry::layer().with_tracer(tracer));
        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!("mcp_remote_structured_result_test");
            let _entered = span.enter();
            let key = harnx_toolset::CAPABILITY_STRUCTURED_RESULT;
            let params = call_params(&invocation(&[key])).expect("params");
            let meta = params.meta.as_ref().expect("request _meta");
            assert_eq!(meta.get(key), Some(&Value::Bool(true)));
            assert!(
                params.traceparent().is_some(),
                "traceparent stays beside it"
            );
        });
    }
}
