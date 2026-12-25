//! Which upstream failures mean the MCP session itself is gone, so the
//! connection has to be replaced before the next request.

use rmcp::model::{ErrorCode, ErrorData};
use rmcp::service::ServiceError;
use rmcp::transport::streamable_http_client::StreamableHttpError;

use crate::authenticated_http::SafeHttpError;

/// The message rmcp puts in the JSON-RPC error it builds when resuming an
/// interrupted response stream finds the session expired.
const RMCP_SESSION_EXPIRED: &str = "Session expired (HTTP 404)";

/// Whether a call failure means the upstream session is gone: the transport
/// closed, or the upstream answered a request on this session with 404
/// (expired session). rmcp reports an expired session on the POST itself as
/// a transport send error, and on an interrupted response stream as an
/// internal JSON-RPC error with a fixed message.
pub(crate) fn session_lost(error: &ServiceError) -> bool {
    transport_lost(error)
        || internal_error(error).is_some_and(|error| error.message.starts_with("Session expired"))
}

/// [`session_lost`] for the stdio proxy, which forwards upstream JSON-RPC
/// errors as ordinary answers. Only the exact error rmcp builds counts, so an
/// upstream whose own message starts with "Session expired" keeps its
/// connection.
pub(crate) fn proxy_session_lost(error: &ServiceError) -> bool {
    transport_lost(error)
        || internal_error(error)
            .is_some_and(|error| error.message == RMCP_SESSION_EXPIRED && error.data.is_none())
}

fn internal_error(error: &ServiceError) -> Option<&ErrorData> {
    match error {
        ServiceError::McpError(error) if error.code == ErrorCode::INTERNAL_ERROR => Some(error),
        _ => None,
    }
}

fn transport_lost(error: &ServiceError) -> bool {
    match error {
        ServiceError::TransportClosed => true,
        ServiceError::TransportSend(transport) => {
            let source = transport.error.as_ref();
            // qual:allow(coupling, deh) reason: "rmcp boxes the HTTP client's error; a downcast is the only way to read its variant."
            // The authenticated client and the stdio proxy's plain client
            // carry different HTTP error types.
            ends_session(source.downcast_ref::<StreamableHttpError<SafeHttpError>>())
                || ends_session(source.downcast_ref::<StreamableHttpError<reqwest::Error>>())
        }
        _ => false,
    }
}

fn ends_session<E>(error: Option<&StreamableHttpError<E>>) -> bool
where
    E: std::error::Error + Send + Sync + 'static,
{
    matches!(
        error,
        Some(
            StreamableHttpError::SessionExpired
                | StreamableHttpError::TransportChannelClosed
                | StreamableHttpError::UnexpectedEndOfStream
        )
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::transport::DynamicTransportError;

    fn transport_send<E: std::error::Error + Send + Sync + 'static>(error: E) -> ServiceError {
        ServiceError::TransportSend(DynamicTransportError::from_parts(
            "test-transport",
            std::any::TypeId::of::<()>(),
            Box::new(error),
        ))
    }

    fn internal(message: &'static str) -> ServiceError {
        ServiceError::McpError(ErrorData::internal_error(message, None))
    }

    #[test]
    fn expired_session_errors_count_as_session_loss() {
        for lost in [session_lost, proxy_session_lost] {
            assert!(lost(&ServiceError::TransportClosed));
            assert!(lost(&internal(RMCP_SESSION_EXPIRED)));
            assert!(!lost(&internal("boom")));
            assert!(!lost(&ServiceError::McpError(ErrorData::invalid_params(
                RMCP_SESSION_EXPIRED,
                None
            ))));
        }
    }

    #[test]
    fn transport_errors_are_classified_for_both_http_clients() {
        for lost in [session_lost, proxy_session_lost] {
            assert!(lost(&transport_send(
                StreamableHttpError::<SafeHttpError>::SessionExpired
            )));
            assert!(lost(&transport_send(
                StreamableHttpError::<reqwest::Error>::SessionExpired
            )));
            assert!(lost(&transport_send(
                StreamableHttpError::<reqwest::Error>::TransportChannelClosed
            )));
            assert!(lost(&transport_send(
                StreamableHttpError::<reqwest::Error>::UnexpectedEndOfStream
            )));
            assert!(!lost(&transport_send(
                StreamableHttpError::<reqwest::Error>::ServerDoesNotSupportSse
            )));
        }
    }

    #[test]
    fn stdio_proxy_ignores_upstream_errors_that_mention_an_expired_session() {
        let lookalike = internal("Session expired; log in to the ticket system again");
        assert!(session_lost(&lookalike));
        assert!(!proxy_session_lost(&lookalike));
        assert!(!proxy_session_lost(&ServiceError::McpError(
            ErrorData::internal_error(
                RMCP_SESSION_EXPIRED,
                Some(serde_json::json!({ "from": "upstream" }))
            )
        )));
    }
}
