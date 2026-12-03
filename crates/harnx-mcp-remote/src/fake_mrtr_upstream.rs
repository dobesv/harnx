//! Test-only fake upstream that answers every `tools/call` with one fixed
//! MRTR `input_required` result, connected over an in-memory pipe with the
//! production negotiation ladder. Native and shared NATS mode tests use it to
//! drive `InputRequiredResult`s through the real dispatch path.
// Sampling is deprecated in rmcp, but it is the request kind harnx can't
// present, which is what these tests need.
#![allow(deprecated)]

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CreateMessageRequest, CreateMessageRequestParams,
    ElicitRequest, ElicitRequestParams, InputRequest, InputRequests, InputRequiredResult,
    ServerConfig,
};
use rmcp::service::{RequestContext, RoleClient, RoleServer};
use rmcp::transport::async_rw::AsyncRwTransport;
use rmcp::ServerHandler;
use serde_json::json;

use crate::client_handler::RemoteClientHandler;
use crate::native::upstream_connector::{connect_over, UpstreamConnection};

struct FakeMrtrUpstream {
    response: InputRequiredResult,
}

impl ServerHandler for FakeMrtrUpstream {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            rmcp::model::ServerCapabilities::builder()
                .enable_tools()
                .build(),
        )
    }

    async fn call_tool(
        &self,
        _request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, rmcp::model::ErrorData> {
        Ok(self.response.clone().into())
    }
}

/// Connect to a fake upstream that answers every call with `response`.
pub(crate) async fn connect(response: InputRequiredResult) -> UpstreamConnection {
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (server_read, server_write) = tokio::io::split(server_io);
    let (client_read, client_write) = tokio::io::split(client_io);
    let server_transport = AsyncRwTransport::<RoleServer, _, _>::new(server_read, server_write);
    let client_transport = AsyncRwTransport::<RoleClient, _, _>::new(client_read, client_write);
    tokio::spawn(async move {
        let server = FakeMrtrUpstream { response };
        // The returned service drives the connection; keep it for the test.
        // A failure here is not reported: the client's `connect_over` below
        // already fails the test if the handshake doesn't happen, and a test
        // that closes the session on purpose can end this side's wait early.
        if let Ok(service) = rmcp::service::serve_server(server, server_transport).await {
            std::mem::forget(service);
        }
    });
    let connection = connect_over(RemoteClientHandler, client_transport)
        .await
        .expect("connect to the fake MRTR upstream");
    assert!(
        connection
            .negotiated
            .as_ref()
            .is_some_and(|version| *version >= rmcp::model::ProtocolVersion::V_2026_07_28),
        "the fake upstream must negotiate an MRTR-capable revision"
    );
    connection
}

/// A sampling (`createMessage`) request, which harnx can't turn into a
/// challenge. Its key is upstream-controlled and ends up quoted in the
/// conversion error, so tests put a secret in it.
pub(crate) fn unusable_input_request(key: &str) -> InputRequiredResult {
    let params: CreateMessageRequestParams = serde_json::from_value(json!({
        "messages": [{"role": "user", "content": {"type": "text", "text": "hi"}}],
        "maxTokens": 16
    }))
    .expect("sampling params");
    let mut requests = InputRequests::new();
    requests.insert(
        key.to_owned(),
        InputRequest::CreateMessage(CreateMessageRequest::new(params)),
    );
    InputRequiredResult::new(Some(requests), None)
}

/// A confirm-form elicitation harnx can present as a challenge, with an
/// upstream-written message.
pub(crate) fn confirm_request(message: &str) -> InputRequiredResult {
    let mut requests = InputRequests::new();
    requests.insert(
        "confirm".to_owned(),
        InputRequest::Elicitation(ElicitRequest::new(
            ElicitRequestParams::FormElicitationParams {
                meta: None,
                message: message.to_owned(),
                requested_schema: serde_json::from_value(
                    json!({"type": "object", "properties": {}}),
                )
                .expect("empty schema"),
            },
        )),
    );
    InputRequiredResult::new(Some(requests), None)
}

/// A one-field form elicitation, which harnx presents as an A2UI surface
/// that quotes the upstream-written message as its prompt text.
pub(crate) fn form_request(message: &str) -> InputRequiredResult {
    let mut requests = InputRequests::new();
    requests.insert(
        "form".to_owned(),
        InputRequest::Elicitation(ElicitRequest::new(
            ElicitRequestParams::FormElicitationParams {
                meta: None,
                message: message.to_owned(),
                requested_schema: serde_json::from_value(json!({
                    "type": "object",
                    "properties": {
                        "answer": {"type": "string"}
                    }
                }))
                .expect("one-field schema"),
            },
        )),
    );
    InputRequiredResult::new(Some(requests), None)
}

/// A harnx challenge carried in the MRTR result's `_meta`, the way a harnx
/// tool server sends `url` and hand-built `a2ui` challenges. The input
/// request beside it is a placeholder confirm under the challenge's key.
pub(crate) fn harnx_challenge(input: &harnx_toolset::ToolInputRequired) -> InputRequiredResult {
    let mut response = confirm_request("placeholder");
    let request = response
        .input_requests
        .take()
        .and_then(|requests| requests.into_values().next())
        .expect("placeholder request");
    let mut requests = InputRequests::new();
    requests.insert(input.key.clone(), request);
    response.input_requests = Some(requests);
    response.request_state =
        harnx_toolset_server::mrtr::request_state_from_value(&input.request_state)
            .expect("encodable request state");
    let mut meta = serde_json::Map::new();
    meta.insert(
        harnx_toolset_server::mrtr::HARNX_INPUT_REQUIRED_META_KEY.to_owned(),
        serde_json::to_value(input).expect("serializable challenge"),
    );
    response.with_meta(rmcp::model::MetaObject(meta))
}
