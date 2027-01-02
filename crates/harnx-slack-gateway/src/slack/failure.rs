// SPDX-License-Identifier: MIT OR Apache-2.0

//! What can go wrong with a call to Slack, by what the caller can do about it.

use slack_morphism::{errors::SlackClientError, listener::HttpStatusCode};
use std::time::Duration;

/// Never holds Slack's answer or the request, which contain message text.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SlackFailure {
    #[error("Slack asks to wait {retry_after:?}")]
    RateLimited { retry_after: Duration },
    #[error("the message takes no more text")]
    StreamEnded,
    #[error("the person stopped the message")]
    StoppedByUser,
    #[error("the message is too long")]
    TooLong,
    #[error("the thread is gone or takes no messages")]
    ThreadGone,
    /// The call may work later. It may also have worked already, when only the answer was lost.
    #[error("Slack can't be reached or has a problem: {0}")]
    Temporary(String),
    #[error("Slack refused the call: {0}")]
    Refused(String),
}

/// The wait when Slack limits the rate without naming one.
const DEFAULT_RETRY_AFTER: Duration = Duration::from_secs(1);

const TIMEOUT: &str = "timeout";

impl SlackFailure {
    pub(super) fn timeout() -> Self {
        Self::Temporary(TIMEOUT.into())
    }

    /// Whether the call took all the time that it may take.
    pub fn is_timeout(&self) -> bool {
        matches!(self, Self::Temporary(reason) if reason == TIMEOUT)
    }

    /// The answer isn't one Slack gives, so nobody knows whether the call worked.
    pub(super) fn unreadable() -> Self {
        Self::Temporary("unreadable answer".into())
    }

    /// Whether Slack says that the token itself is no good, which only an operator can change. A
    /// workspace that is being moved or only allows some networks refuses calls too, but that says
    /// nothing about the token.
    pub fn is_about_the_token(&self) -> bool {
        const CODES: [&str; 6] = [
            "invalid_auth",
            "account_inactive",
            "token_revoked",
            "token_expired",
            "not_authed",
            "not_allowed_token_type",
        ];
        matches!(self, Self::Refused(code) if CODES.contains(&code.as_str()))
    }

    /// The variant's name, for metrics.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::RateLimited { .. } => "rate_limited",
            Self::StreamEnded => "stream_ended",
            Self::StoppedByUser => "stopped_by_user",
            Self::TooLong => "too_long",
            Self::ThreadGone => "thread_gone",
            Self::Temporary(_) => "temporary",
            Self::Refused(_) => "refused",
        }
    }

    fn from_code(code: String) -> Self {
        match code.as_str() {
            // Usually HTTP 429, but listed among the error codes of the methods too.
            "ratelimited" | "rate_limited" => Self::RateLimited {
                retry_after: DEFAULT_RETRY_AFTER,
            },
            "message_not_in_streaming_state" | "message_not_found" => Self::StreamEnded,
            "stopped_by_user" => Self::StoppedByUser,
            "msg_too_long" => Self::TooLong,
            "channel_not_found"
            | "is_archived"
            | "messages_tab_disabled"
            | "cannot_reply_to_message" => Self::ThreadGone,
            "internal_error" | "service_unavailable" | "fatal_error" => Self::Temporary(code),
            _ => Self::Refused(code),
        }
    }

    fn from_status(status: HttpStatusCode) -> Self {
        let shown = format!("HTTP {}", status.as_u16());
        if status.is_server_error() {
            Self::Temporary(shown)
        } else {
            Self::Refused(shown)
        }
    }
}

impl From<SlackClientError> for SlackFailure {
    /// Most of the library's errors print Slack's whole answer, so only the code or status is
    /// taken from them.
    // qual:allow(iosp) — one match from the library's errors to ours; splitting it would hide a case.
    fn from(error: SlackClientError) -> Self {
        match error {
            SlackClientError::ApiError(error) => Self::from_code(error.code),
            SlackClientError::RateLimitError(error) => Self::RateLimited {
                retry_after: error.retry_after.unwrap_or(DEFAULT_RETRY_AFTER),
            },
            SlackClientError::HttpError(error) => Self::from_status(error.status_code),
            SlackClientError::ProtocolError(_) => Self::unreadable(),
            _ => Self::Temporary("connection error".into()),
        }
    }
}
