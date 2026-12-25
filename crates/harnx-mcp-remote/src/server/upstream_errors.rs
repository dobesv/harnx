//! What the proxy tells its client when an upstream request or handshake
//! fails, and which upstream text it withholds.

use rmcp::model::{CallToolResult, ContentBlock, ErrorData};
use rmcp::service::{ClientInitializeError, ServiceError};
use rmcp::transport::streamable_http_client::StreamableHttpError;

use crate::authenticated_http::SafeHttpError;

/// Replaces untrusted upstream text in failed tool results and decoded MCP
/// service errors under client-credentials mode. Upstream text can echo the
/// presented token (including a token that was retired mid-flight by a
/// rotation), so no part of it can be forwarded without a redaction
/// guarantee we cannot give here.
pub(crate) const SAFE_UPSTREAM_FAILURE: &str =
    "remote MCP call failed; upstream error output was withheld";

/// Maps service/transport errors to JSON-RPC error frames.
/// Per SEP-1303, transport and lifecycle errors legitimately remain as
/// `Err(ErrorData)` rather than passing through as domain errors.
pub(super) fn proxy_error(err: ServiceError) -> ErrorData {
    // Preserve the existing JSON-RPC error mapping and upstream message text.
    ErrorData::internal_error(err.to_string(), None)
}

/// Renders the OAuth transport's positively identified safe diagnostic, or
/// `None` when the chain is not one.
///
/// `AuthenticatedHttp::safe_error` reduces every HTTP failure to its own
/// app-authored `SafeHttpError` text or to one of rmcp's static labels
/// before rmcp's worker ever sees it. But rmcp also builds transport errors
/// *after* the adapter already ran: session recovery wraps the upstream
/// JSON-RPC error in `ReinitializationFailed` (its Display embeds the
/// upstream message and data), and response parsing keeps a body preview in
/// `UnexpectedServerResponse`. Those, and any unclassified chain, carry
/// upstream-controlled text and must not be displayed.
// qual:allow(coupling, deh) reason: "The downcast is the security boundary itself: only a transport chain positively identified as the shared adapter's own error type may display, and rmcp gives no other way to recover the concrete type from DynamicTransportError's boxed source."
pub(super) fn oauth_safe_transport_text(
    chain: &(dyn std::error::Error + Send + Sync + 'static),
) -> Option<String> {
    match chain.downcast_ref::<StreamableHttpError<SafeHttpError>>()? {
        // The adapter/provider's safe, status-bearing diagnostics.
        StreamableHttpError::Client(safe) => Some(safe.to_string()),
        // rmcp-owned static labels and numeric status metadata; none of it
        // is upstream-derived.
        StreamableHttpError::HttpStatus(_)
        | StreamableHttpError::SessionExpired
        | StreamableHttpError::SessionRecoveryTimeout
        | StreamableHttpError::ServerDoesNotSupportSse
        | StreamableHttpError::ServerDoesNotSupportDeleteSession
        | StreamableHttpError::UnexpectedEndOfStream
        | StreamableHttpError::ResponseBodyTooLarge { .. }
        | StreamableHttpError::TransportChannelClosed
        | StreamableHttpError::MissingSessionIdInResponse
        | StreamableHttpError::ControlRequestTimeout => Some(chain.to_string()),
        // Untrusted: upstream JSON-RPC error text (ReinitializationFailed),
        // upstream body previews (UnexpectedServerResponse), upstream header
        // values (UnexpectedContentType, AuthRequired, InsufficientScope) and
        // everything unclassified fail closed.
        _ => None,
    }
}

/// Client-credentials mode error mapping. Decoded MCP service errors keep
/// their error code with static text. Transport errors keep the shared
/// adapter's safe status-bearing diagnostics only when positively identified
/// as such; every other variant — including rmcp's session-recovery errors,
/// whose Display embeds upstream JSON-RPC message and data — is replaced
/// with the static fallback (B1).
pub(crate) fn oauth_proxy_error(err: ServiceError) -> ErrorData {
    match err {
        ServiceError::McpError(error) => ErrorData::new(error.code, SAFE_UPSTREAM_FAILURE, None),
        ServiceError::TransportSend(transport) => {
            match oauth_safe_transport_text(transport.error.as_ref()) {
                Some(safe) => ErrorData::internal_error(safe, None),
                None => ErrorData::internal_error(SAFE_UPSTREAM_FAILURE, None),
            }
        }
        // Local lifecycle variants are rmcp-owned labels, but they are not
        // audited against upstream-controlled content; fail closed.
        other => {
            let _ = other;
            ErrorData::internal_error(SAFE_UPSTREAM_FAILURE, None)
        }
    }
}

/// Renders an initialize failure for the connect-path JSON-RPC frame under
/// client-credentials mode. The transport chain is safe only when the
/// adapter's own diagnostic can be positively identified; `ConnectionClosed`
/// carries local rmcp stage labels only. Everything else — decoded JSON-RPC
/// initialize errors (`JsonRpcError`), messages/results Debug-printed by
/// `ExpectedInitResponse`/`ExpectedInitResult`, unknown future variants —
/// gets the static fallback (B9).
pub(crate) fn oauth_connect_error_text(err: &ClientInitializeError) -> String {
    match err {
        ClientInitializeError::TransportError { error, .. } => {
            oauth_safe_transport_text(error.error.as_ref())
        }
        ClientInitializeError::ConnectionClosed(_) => Some(err.to_string()),
        _ => None,
    }
    .unwrap_or_else(|| SAFE_UPSTREAM_FAILURE.to_string())
}

/// Replace an `is_error: true` tool result's content with a static safe
/// diagnostic, preserving the failure flag and result envelope. This is an
/// `Ok` service response, so it never went through `proxy_error`; successful
/// results are never touched.
pub(crate) fn safe_tool_error() -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(SAFE_UPSTREAM_FAILURE)])
}
