use harnx_toolset::ToolInvokeError;
use reqwest::StatusCode;
use serde::Serialize;

/// Operator configuration/compilation failure. Never contains credential values.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct DispatchConfigError(pub(super) String);

impl DispatchConfigError {
    pub(super) fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

#[derive(Debug, Serialize)]
pub(super) struct DispatchError {
    kind: &'static str,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
}

impl DispatchError {
    fn new(kind: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            status: None,
        }
    }

    pub(super) fn invalid(message: &'static str) -> Self {
        Self::new("invalid_input", message)
    }

    pub(super) fn limit(message: &'static str) -> Self {
        Self::new("limit_exceeded", message)
    }

    pub(super) fn transport(message: &'static str) -> Self {
        Self::new("transport_error", message)
    }

    pub(super) fn http(status: StatusCode, message: String) -> Self {
        Self::new("http_error", message).with_status(status)
    }

    pub(super) fn with_status(mut self, status: StatusCode) -> Self {
        self.status = Some(status.as_u16());
        self
    }

    // qual:allow(iosp) — classify without formatting the untrusted reqwest error.
    pub(super) fn network(error: &reqwest::Error) -> Self {
        // reqwest's Display and error sources can carry URLs and peer data.
        let message = if error.is_timeout() {
            "API request timed out"
        } else if error.is_connect() {
            "API connection failed (check destination policy and TLS configuration)"
        } else {
            "API HTTP exchange failed"
        };
        Self::transport(message)
    }
}

impl From<DispatchError> for ToolInvokeError {
    fn from(error: DispatchError) -> Self {
        let payload = serde_json::json!({"error": error});
        Self::Recoverable(payload.to_string())
    }
}

pub(super) type DispatchResult<T> = Result<T, DispatchError>;
