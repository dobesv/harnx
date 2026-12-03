//! The shared-credential toolset served over NATS: forwards each call on the
//! shared upstream session and maps failures to safe tool errors.

use async_trait::async_trait;
use harnx_nats_common::connect::NatsConnection;
use harnx_toolset::{ToolInvocation, ToolInvocationContext, ToolInvokeError, ToolSpec, Toolset};
use harnx_toolset_server::result_limits::ResultLimits;
use rmcp::service::ServiceError;
use rmcp::transport::streamable_http_client::StreamableHttpError;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::upstream::{oauth_connect_detail, ConnectError, SharedUpstream};
use super::SESSION_LOST_MESSAGE;
use crate::authenticated_http::SafeHttpError;
use crate::message_patches::MessagePatches;
use crate::native::toolset::transport::{dispatch_call, patched_result, CallFailure};
use crate::server::{oauth_proxy_error, safe_tool_error};

/// What a client-credentials caller sees when the upstream asks for input.
/// The upstream's own text (message, schema, request keys) is withheld.
const WITHHELD_INPUT_REQUEST: &str =
    "the remote MCP server asked for input, which harnx does not present in client-credentials mode";

pub(super) struct SharedToolset {
    name: String,
    tools: Vec<ToolSpec>,
    instructions_template: Option<String>,
    upstream: SharedUpstream,
    result_limits: ResultLimits,
    client_credentials: bool,
    patches: MessagePatches,
}

impl SharedToolset {
    /// Fetch the startup catalog and build the toolset around `upstream`.
    /// Oversized results are stored through `connection`'s JetStream. The
    /// message patches apply to the startup listing and to every call.
    pub(super) async fn start(
        name: String,
        upstream: SharedUpstream,
        connection: &NatsConnection,
        client_credentials: bool,
        patches: MessagePatches,
    ) -> anyhow::Result<Self> {
        let catalog = upstream.startup(client_credentials, &patches).await?;
        let result_limits = ResultLimits::default().with_storage(
            async_nats::jetstream::new(connection.client.clone()),
            connection.replicas,
        );
        log::info!(
            "harnx-mcp-remote: registering {} upstream tool(s) on NATS",
            catalog.tools.len()
        );
        Ok(Self {
            name,
            tools: catalog.tools,
            instructions_template: catalog.instructions_template,
            upstream,
            result_limits,
            client_credentials,
            patches,
        })
    }

    async fn call(&self, invocation: &ToolInvocation) -> Result<Value, ToolInvokeError> {
        let lease = self
            .upstream
            .lease()
            .await
            .map_err(|error| self.reconnect_error(error))?;
        match dispatch_call(
            invocation,
            &lease.connection.peer,
            &self.patches,
            &self.name,
        )
        .await
        {
            Ok(result) => self.tool_result(result),
            Err(CallFailure::Service(error)) => {
                if session_lost(&error) || lease.connection.peer.is_transport_closed() {
                    return Err(self.forget_lost_session(lease.generation).await);
                }
                Err(ToolInvokeError::Recoverable(self.service_error(error)))
            }
            Err(CallFailure::Exited) => Err(self.forget_lost_session(lease.generation).await),
            Err(CallFailure::Tool(ToolInvokeError::InputRequired(challenge))) => {
                Err(self.input_required(challenge))
            }
            Err(CallFailure::Tool(error)) => Err(error),
            Err(CallFailure::UnusableInputRequest(text)) => Err(ToolInvokeError::Recoverable(
                self.input_request_error(&text),
            )),
        }
    }

    /// Forget the session a call saw go away. The call itself is not
    /// retried: the upstream may already have run it.
    async fn forget_lost_session(&self, generation: u64) -> ToolInvokeError {
        self.upstream.invalidate(generation).await;
        ToolInvokeError::Recoverable(SESSION_LOST_MESSAGE.into())
    }

    /// An upstream MRTR challenge harnx can present. Client-credentials mode
    /// withholds it the way the stdio proxy does (rmcp's `call_tool` turns
    /// any `input_required` reply into `UnexpectedResponse`, which
    /// `oauth_proxy_error` reduces to the static failure): the message,
    /// schema and surface are upstream-written text that can echo the
    /// presented token, and that mode never forwards upstream text. Other
    /// modes forward it so the user can answer it, with the configured
    /// credentials redacted from its display text, or withhold it when a
    /// credential sits in its link or surface structure; see
    /// [`super::challenge`].
    fn input_required(&self, challenge: Box<harnx_toolset::ToolInputRequired>) -> ToolInvokeError {
        self.challenge_auth().map_or_else(
            || ToolInvokeError::Recoverable(WITHHELD_INPUT_REQUEST.into()),
            |auth| super::challenge::forward(challenge, auth),
        )
    }

    /// The redactor for forwarded challenges, or `None` in client-credentials
    /// mode, which withholds them.
    fn challenge_auth(&self) -> Option<&dyn crate::UpstreamAuth> {
        (!self.client_credentials).then(|| self.upstream.auth())
    }

    /// Client-credentials mode drops the upstream's text entirely, as it
    /// does for every other upstream-sourced error; other modes redact it.
    fn input_request_error(&self, text: &str) -> String {
        if self.client_credentials {
            return WITHHELD_INPUT_REQUEST.to_owned();
        }
        self.upstream.auth().redact(text).into_owned()
    }

    /// Client-credentials mode replaces a failed result with the stdio
    /// proxy's static safe error: its content, structured content and
    /// `_meta` are untrusted upstream data that can echo the presented
    /// token. Only the failure flag survives. `--tool-result-patch` runs
    /// after that decision, as in the stdio proxy, on the redacted result.
    fn tool_result(&self, result: rmcp::model::CallToolResult) -> Result<Value, ToolInvokeError> {
        let result = if self.client_credentials && result.is_error == Some(true) {
            safe_tool_error()
        } else {
            result
        };
        patched_result(result, self.upstream.auth(), &self.patches, &self.name)
    }

    fn service_error(&self, error: ServiceError) -> String {
        if self.client_credentials {
            return oauth_proxy_error(error).message.into_owned();
        }
        format!(
            "upstream call failed: {}",
            self.upstream.auth().redact(&error.to_string())
        )
    }

    fn reconnect_error(&self, error: ConnectError) -> ToolInvokeError {
        let detail = if self.client_credentials {
            oauth_connect_detail(&error)
        } else {
            self.upstream
                .auth()
                .redact(&format!("{error:#}"))
                .into_owned()
        };
        ToolInvokeError::Recoverable(format!(
            "reconnect to the remote MCP server failed: {detail}"
        ))
    }
}

/// Whether a call failure means the upstream session is gone: the transport
/// closed, or the upstream answered a request on this session with 404
/// (expired session). rmcp reports an expired session on the POST itself as
/// a transport send error, and on an interrupted response stream as an
/// internal JSON-RPC error with a fixed message.
fn session_lost(error: &ServiceError) -> bool {
    match error {
        ServiceError::TransportClosed => true,
        ServiceError::TransportSend(transport) => matches!(
            transport
                .error
                .as_ref()
                .downcast_ref::<StreamableHttpError<SafeHttpError>>(),
            Some(
                StreamableHttpError::SessionExpired
                    | StreamableHttpError::TransportChannelClosed
                    | StreamableHttpError::UnexpectedEndOfStream
            )
        ),
        ServiceError::McpError(error) => {
            error.code == rmcp::model::ErrorCode::INTERNAL_ERROR
                && error.message.starts_with("Session expired")
        }
        _ => false,
    }
}

#[async_trait]
impl Toolset for SharedToolset {
    fn instructions_template(&self) -> Option<String> {
        self.instructions_template.clone()
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn tools(&self) -> Vec<ToolSpec> {
        self.tools.clone()
    }

    async fn invoke(
        &self,
        tool: &str,
        args: Value,
        cancel: CancellationToken,
    ) -> Result<Value, ToolInvokeError> {
        let invocation = ToolInvocation {
            tool: tool.to_owned(),
            args,
            context: ToolInvocationContext::default(),
            cancel,
        };
        let result = self.call(&invocation).await?;
        self.result_limits.normalize(result, None).await
    }

    /// Bounded like `BridgeToolset::invoke_with_context`: an oversized result
    /// is stored as an attachment for the trusted invoking session, or
    /// replaced with a bounded error when there is none.
    async fn invoke_with_context(
        &self,
        invocation: ToolInvocation,
    ) -> Result<Value, ToolInvokeError> {
        let session = invocation
            .context
            .invoking_session
            .clone()
            .map(|session| harnx_core::cid_url::SessionRef::new(session.agent, session.session_id))
            .transpose()
            .map_err(|error| {
                ToolInvokeError::Recoverable(format!("invalid caller session: {error}"))
            })?;
        let result = self.call(&invocation).await?;
        self.result_limits.normalize(result, session.as_ref()).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authenticated_http::AuthenticatedHttp;
    use crate::native::upstream_auth::StaticHeaderAuth;
    use crate::transport::SharedUpstreamParts;
    use rmcp::model::ErrorData;
    use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
    use std::sync::Arc;

    const BEARER: &str = "unit-bearer-3f9c";
    const HEADER_VALUE: &str = "unit-header-81d2";

    fn toolset(client_credentials: bool) -> SharedToolset {
        let mut custom = std::collections::HashMap::new();
        custom.insert(
            reqwest::header::HeaderName::from_static("x-api-key"),
            reqwest::header::HeaderValue::from_static(HEADER_VALUE),
        );
        let auth = StaticHeaderAuth::new(Some(BEARER), custom).expect("valid bearer");
        let upstream = SharedUpstream::new(SharedUpstreamParts {
            http: AuthenticatedHttp {
                http: reqwest::Client::new(),
                auth: Arc::new(auth),
            },
            config: StreamableHttpClientTransportConfig::with_uri("http://127.0.0.1:9/mcp"),
        });
        SharedToolset {
            name: "unit".to_owned(),
            tools: Vec::new(),
            instructions_template: None,
            upstream,
            result_limits: ResultLimits::default(),
            client_credentials,
            patches: MessagePatches::default(),
        }
    }

    fn echoing_error() -> ConnectError {
        Arc::new(anyhow::anyhow!(
            "upstream said: Bearer {BEARER}, x-api-key={HEADER_VALUE}"
        ))
    }

    fn recoverable_text(error: ToolInvokeError) -> String {
        match error {
            ToolInvokeError::Recoverable(text) => text,
            other => panic!("expected a recoverable error, got {other:?}"),
        }
    }

    #[test]
    fn reconnect_error_redacts_configured_credentials() {
        harnx_core::require_nextest();
        let text = recoverable_text(toolset(false).reconnect_error(echoing_error()));
        assert!(
            text.starts_with("reconnect to the remote MCP server failed: "),
            "{text}"
        );
        assert!(text.contains("upstream said"), "{text}");
        assert!(!text.contains(BEARER), "{text}");
        assert!(!text.contains(HEADER_VALUE), "{text}");
    }

    #[test]
    fn client_credentials_reconnect_error_drops_upstream_text() {
        harnx_core::require_nextest();
        let text = recoverable_text(toolset(true).reconnect_error(echoing_error()));
        assert_eq!(
            text,
            format!(
                "reconnect to the remote MCP server failed: {}",
                crate::server::SAFE_UPSTREAM_FAILURE
            )
        );
    }

    #[test]
    fn startup_error_redacts_configured_credentials_outside_client_credentials() {
        harnx_core::require_nextest();
        let toolset = toolset(false);
        let text = format!(
            "{:#}",
            toolset.upstream.startup_error(&echoing_error(), false)
        );
        assert!(text.starts_with("start shared NATS mode: "), "{text}");
        assert!(text.contains("upstream said"), "{text}");
        assert!(!text.contains(BEARER), "{text}");
        assert!(!text.contains(HEADER_VALUE), "{text}");
    }

    /// A toolset whose live session is a fake upstream answering every call
    /// with `response`.
    async fn answering(
        client_credentials: bool,
        response: rmcp::model::InputRequiredResult,
    ) -> SharedToolset {
        let toolset = toolset(client_credentials);
        toolset
            .upstream
            .install(crate::fake_mrtr_upstream::connect(response).await)
            .await;
        toolset
    }

    async fn call_error(toolset: &SharedToolset) -> ToolInvokeError {
        let invocation = ToolInvocation {
            tool: "ask".to_owned(),
            args: Value::Null,
            context: ToolInvocationContext::default(),
            cancel: CancellationToken::new(),
        };
        toolset
            .call(&invocation)
            .await
            .expect_err("an input request is not a tool result")
    }

    /// Upstream-chosen request key that quotes both configured secrets.
    fn leaky_key() -> String {
        format!("sample-{BEARER}-{HEADER_VALUE}")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unusable_input_request_is_redacted_on_the_call_path() {
        harnx_core::require_nextest();
        let toolset = answering(
            false,
            crate::fake_mrtr_upstream::unusable_input_request(&leaky_key()),
        )
        .await;
        let text = recoverable_text(call_error(&toolset).await);
        assert!(text.contains("needs sampling"), "{text}");
        assert!(text.contains("sample-"), "{text}");
        assert!(!text.contains(BEARER), "{text}");
        assert!(!text.contains(HEADER_VALUE), "{text}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn client_credentials_unusable_input_request_is_static_on_the_call_path() {
        harnx_core::require_nextest();
        let toolset = answering(
            true,
            crate::fake_mrtr_upstream::unusable_input_request(&leaky_key()),
        )
        .await;
        assert_eq!(
            recoverable_text(call_error(&toolset).await),
            WITHHELD_INPUT_REQUEST
        );
    }

    /// Matches the stdio proxy, which never forwards an `input_required`
    /// reply in client-credentials mode.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn client_credentials_presentable_input_request_is_withheld() {
        harnx_core::require_nextest();
        let toolset = answering(
            true,
            crate::fake_mrtr_upstream::confirm_request(&format!("Confirm with {BEARER}?")),
        )
        .await;
        assert_eq!(
            recoverable_text(call_error(&toolset).await),
            WITHHELD_INPUT_REQUEST
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn presentable_input_request_is_forwarded_outside_client_credentials() {
        harnx_core::require_nextest();
        let toolset = answering(
            false,
            crate::fake_mrtr_upstream::confirm_request("Proceed?"),
        )
        .await;
        match call_error(&toolset).await {
            ToolInvokeError::InputRequired(challenge) => assert_eq!(challenge.key, "confirm"),
            other => panic!("expected a challenge, got {other:?}"),
        }
    }

    async fn forwarded_challenge(
        response: rmcp::model::InputRequiredResult,
    ) -> harnx_toolset::ToolInputRequired {
        let toolset = answering(false, response).await;
        match call_error(&toolset).await {
            ToolInvokeError::InputRequired(challenge) => *challenge,
            other => panic!("expected a challenge, got {other:?}"),
        }
    }

    /// The upstream's challenge text reaches every NATS caller, so the
    /// configured credentials are redacted from its message and summary.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn forwarded_confirm_challenge_redacts_configured_credentials() {
        harnx_core::require_nextest();
        let challenge = forwarded_challenge(crate::fake_mrtr_upstream::confirm_request(&format!(
            "Send Bearer {BEARER} with x-api-key {HEADER_VALUE}?"
        )))
        .await;
        let text = serde_json::to_string(&challenge).expect("serializable");
        assert!(!text.contains(BEARER), "{text}");
        assert!(!text.contains(HEADER_VALUE), "{text}");
        let message = challenge.message.as_deref().expect("confirm message");
        assert!(message.starts_with("Send "), "{message}");
        assert!(message.ends_with('?'), "{message}");
        assert_eq!(challenge.key, "confirm");
    }

    /// An A2UI surface built from the upstream's form quotes its message
    /// as prompt text; that copy is redacted too, not just the summary.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn forwarded_form_challenge_redacts_its_surface() {
        harnx_core::require_nextest();
        let challenge = forwarded_challenge(crate::fake_mrtr_upstream::form_request(&format!(
            "Token {BEARER} expired; paste the key after {HEADER_VALUE}"
        )))
        .await;
        assert_eq!(challenge.kind, harnx_toolset::ToolInputRequired::KIND_A2UI);
        assert!(challenge.surface.is_some(), "{challenge:?}");
        let text = serde_json::to_string(&challenge).expect("serializable");
        assert!(!text.contains(BEARER), "{text}");
        assert!(!text.contains(HEADER_VALUE), "{text}");
        let surface = challenge.surface.as_ref().expect("surface").to_string();
        assert!(surface.contains("paste the key after"), "{surface}");
        assert!(!surface.contains(BEARER), "{surface}");
        assert!(!challenge.summary.contains(BEARER), "{}", challenge.summary);
        assert_eq!(challenge.key, "form");
    }

    /// A challenge without credentials is forwarded exactly as the
    /// upstream wrote it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn secret_free_challenges_are_forwarded_unchanged() {
        harnx_core::require_nextest();
        for response in [
            crate::fake_mrtr_upstream::confirm_request("Proceed with the deploy?"),
            crate::fake_mrtr_upstream::form_request("Pick a display name"),
        ] {
            let expected =
                harnx_toolset_server::mrtr::challenge_from_mrtr(&response).expect("presentable");
            let challenge = forwarded_challenge(response).await;
            assert_eq!(
                serde_json::to_value(&challenge).expect("serializable"),
                serde_json::to_value(&expected).expect("serializable")
            );
        }
    }

    /// A `_meta` challenge from a harnx tool server reaches the NATS caller
    /// through the same sanitation: a safe link is forwarded as written,
    /// one quoting a credential is withheld.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn meta_url_challenge_is_forwarded_or_withheld_by_its_link() {
        harnx_core::require_nextest();
        let safe = harnx_toolset::ToolInputRequired::url(
            "login",
            "https://login.example/start",
            format!("Sign in to replace {BEARER}"),
            serde_json::json!({"step": 1}),
        );
        let challenge =
            forwarded_challenge(crate::fake_mrtr_upstream::harnx_challenge(&safe)).await;
        assert_eq!(challenge.url, safe.url);
        assert_eq!(challenge.key, safe.key);
        assert_eq!(challenge.request_state, safe.request_state);
        assert!(!serde_json::to_string(&challenge)
            .expect("json")
            .contains(BEARER));

        let leaky = harnx_toolset::ToolInputRequired::url(
            "login",
            format!("https://login.example/start?token={BEARER}"),
            "Sign in",
            Value::Null,
        );
        let toolset = answering(false, crate::fake_mrtr_upstream::harnx_challenge(&leaky)).await;
        assert_eq!(
            recoverable_text(call_error(&toolset).await),
            super::super::challenge::WITHHELD_CREDENTIAL_CHALLENGE
        );
    }

    /// A valid A2UI 1.0 form with a data model and a submit `Button`.
    fn login_form(label: &str, default_token: &str) -> Value {
        let surface = serde_json::json!({
            "version": "1.0",
            "createSurface": {
                "surfaceId": "login",
                "dataModel": {"token": default_token},
                "components": [
                    {"id": "root", "component": "Card", "child": "col"},
                    {"id": "col", "component": "Column",
                     "children": ["field-token", "submit_label", "submit"]},
                    {"id": "field-token", "component": "TextField", "label": label,
                     "value": {"@path": "/token"}},
                    {"id": "submit_label", "component": "Text", "text": "Submit"},
                    {"id": "submit", "component": "Button", "child": "submit_label",
                     "action": {"event": {"name": "submit",
                         "context": {"token": {"@path": "/token"}}}}},
                ],
            },
        });
        harnx_core::interaction::surface::validate_surface(&surface).expect("valid surface");
        surface
    }

    /// Through the real dispatch path, a surface's display text is
    /// redacted, and a credential in its data model withholds it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn meta_surface_challenge_redacts_display_text_only() {
        harnx_core::require_nextest();
        let label = format!("Token {HEADER_VALUE} expired");
        let input = harnx_toolset::ToolInputRequired::a2ui(
            "form",
            login_form(&label, ""),
            "Sign in",
            Value::Null,
        );
        let challenge =
            forwarded_challenge(crate::fake_mrtr_upstream::harnx_challenge(&input)).await;
        let redacted = toolset(false)
            .challenge_auth()
            .map(|auth| auth.redact(&label).into_owned())
            .expect("auth");
        assert_eq!(challenge.surface, Some(login_form(&redacted, "")));
        assert!(!serde_json::to_string(&challenge)
            .expect("json")
            .contains(HEADER_VALUE));

        let leaky = harnx_toolset::ToolInputRequired::a2ui(
            "form",
            login_form("Paste your token", BEARER),
            "Sign in",
            Value::Null,
        );
        let toolset = answering(false, crate::fake_mrtr_upstream::harnx_challenge(&leaky)).await;
        assert_eq!(
            recoverable_text(call_error(&toolset).await),
            super::super::challenge::WITHHELD_CREDENTIAL_CHALLENGE
        );
    }

    #[test]
    fn client_credentials_failed_result_keeps_only_the_failure_flag() {
        harnx_core::require_nextest();
        let mut upstream =
            rmcp::model::CallToolResult::error(vec![rmcp::model::ContentBlock::text(format!(
                "used {BEARER}"
            ))]);
        upstream.structured_content = Some(serde_json::json!({ "token": BEARER }));
        let mut meta = serde_json::Map::new();
        meta.insert("debug".to_owned(), serde_json::json!(BEARER));
        upstream.meta = Some(meta.into());
        let value = toolset(true)
            .tool_result(upstream)
            .expect("serialized result");
        assert_eq!(value["isError"], true);
        assert!(value.get("_meta").is_none(), "{value}");
        assert!(value.get("structuredContent").is_none(), "{value}");
        assert!(!value.to_string().contains(BEARER), "{value}");
    }

    #[test]
    fn expired_session_errors_count_as_session_loss() {
        harnx_core::require_nextest();
        assert!(session_lost(&ServiceError::TransportClosed));
        assert!(session_lost(&ServiceError::McpError(
            ErrorData::internal_error("Session expired (HTTP 404)", None)
        )));
        assert!(!session_lost(&ServiceError::McpError(
            ErrorData::internal_error("boom", None)
        )));
        assert!(!session_lost(&ServiceError::McpError(
            ErrorData::invalid_params("Session expired", None)
        )));
    }
}
