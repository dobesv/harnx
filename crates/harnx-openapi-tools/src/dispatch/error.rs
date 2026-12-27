use harnx_toolset::ToolInvokeError;
use reqwest::StatusCode;
use serde::Serialize;

/// Operator configuration/compilation failure. Never contains credential values.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct DispatchConfigError(pub(super) String, pub(super) ConfigErrorKind);

/// Whether an operator configuration failure keeps its own diagnostic even
/// when a caller maps schema/compilation failures to a patch diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ConfigErrorKind {
    Operator,
    IdentityHeader,
    ToolPatch,
}

impl DispatchConfigError {
    pub(super) fn new(message: impl Into<String>) -> Self {
        Self(message.into(), ConfigErrorKind::Operator)
    }

    /// Identity-header configuration failure. The message names the flag and
    /// the header; it must surface as-is, never masked by a patch mapping.
    pub(super) fn identity(message: impl Into<String>) -> Self {
        Self(message.into(), ConfigErrorKind::IdentityHeader)
    }

    /// Whether this failure is about the `--session-id-header` /
    /// `--user-id-header` configuration, so callers can keep its diagnostic
    /// distinct from spec/schema failures.
    pub fn is_identity_header_config(&self) -> bool {
        self.1 == ConfigErrorKind::IdentityHeader
    }

    /// A per-call patch that doesn't compile. The message names its own flag.
    pub(super) fn tool_patch(message: impl Into<String>) -> Self {
        Self(message.into(), ConfigErrorKind::ToolPatch)
    }

    /// Whether this failure is about a per-call patch (`--tool-call-patch`
    /// or `--tool-result-patch`), so callers don't blame `--spec-patch` for it.
    pub fn is_tool_patch_config(&self) -> bool {
        self.1 == ConfigErrorKind::ToolPatch
    }
}

const PATCH_ERROR: &str = "patch_error";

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

    /// The upstream call completed but a result patch failed. Saying so, with
    /// the original status, keeps an agent from repeating a finished write.
    /// `reason` must not contain response data.
    pub(super) fn patch(status: StatusCode, reason: &str) -> Self {
        let message = format!(
            "upstream call completed with HTTP {}, but its result was withheld: {reason}",
            status.as_u16()
        );
        Self::new(PATCH_ERROR, message).with_status(status)
    }

    /// A call patch failed before any request, token requests included, was
    /// sent. `reason` must not contain argument data.
    pub(super) fn call_patch(reason: &str) -> Self {
        Self::new(PATCH_ERROR, format!("no API request was sent: {reason}"))
    }

    /// Tell the operator a call or result patch failed. Other errors can quote the
    /// upstream body, so they must not be logged. This uses `log`, whose logger
    /// the server binary installs: a `tracing` event would be dropped inside the
    /// transport's `NoSubscriber`. That scope doesn't stop `log` records.
    pub(super) fn warn_if_patch_failed(&self, server: &str) {
        if self.kind == PATCH_ERROR {
            log::warn!("API server '{server}': {}", self.message);
        }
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
