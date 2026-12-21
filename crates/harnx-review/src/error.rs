// SPDX-License-Identifier: MIT OR Apache-2.0

use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::Serialize;

pub type Result<T> = std::result::Result<T, Error>;

/// Public errors are fixed messages: git/GitHub responses may contain credentials or private URLs.
#[derive(Clone, Debug, thiserror::Error)]
#[error("{code}: {message}")]
pub struct Error {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: &'static str,
    pub retry_after_seconds: Option<u64>,
}

impl Error {
    pub const fn new(status: StatusCode, code: &'static str, message: &'static str) -> Self {
        Self {
            status,
            code,
            message,
            retry_after_seconds: None,
        }
    }
    pub const fn rate_limited(retry_after_seconds: u64) -> Self {
        Self {
            retry_after_seconds: Some(retry_after_seconds),
            ..Self::new(
                StatusCode::TOO_MANY_REQUESTS,
                "github_rate_limited",
                "GitHub rate limit reached; wait before explicitly retrying",
            )
        }
    }
    /// The repository is still being cloned or fetched by a detached writer job; the
    /// client retries the same request after `retry_after_seconds`.
    pub const fn preparing() -> Self {
        Self {
            retry_after_seconds: Some(crate::policy::PREPARING_RETRY_SECONDS),
            ..Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "preparing",
                "cloning repository; retry shortly",
            )
        }
    }
    pub const fn invalid(message: &'static str) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_request", message)
    }
    pub const fn forbidden() -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            "repository_access_denied",
            "repository Contents read access required",
        )
    }
    pub const fn unavailable() -> Self {
        Self::new(
            StatusCode::GONE,
            "snapshot_unavailable",
            "pinned objects unavailable; saved annotations remain readable",
        )
    }
    pub const fn stale() -> Self {
        Self::new(
            StatusCode::CONFLICT,
            "stale_snapshot",
            "local contents changed; retain editor text and reload comparison",
        )
    }
    pub const fn limit(message: &'static str) -> Self {
        Self::new(StatusCode::PAYLOAD_TOO_LARGE, "resource_limit", message)
    }
    pub const fn upstream() -> Self {
        Self::new(
            StatusCode::BAD_GATEWAY,
            "github_unavailable",
            "GitHub request failed; retry without changing snapshot",
        )
    }
    pub const fn internal() -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "storage_error",
            "repository storage operation failed",
        )
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        #[derive(Serialize)]
        struct ReviewErrorBody {
            error: &'static str,
            message: &'static str,
            #[serde(skip_serializing_if = "Option::is_none")]
            retry_after_seconds: Option<u64>,
        }
        let mut response = (
            self.status,
            Json(ReviewErrorBody {
                error: self.code,
                message: self.message,
                retry_after_seconds: self.retry_after_seconds,
            }),
        )
            .into_response();
        if let Some(seconds) = self.retry_after_seconds {
            response
                .headers_mut()
                .insert(axum::http::header::RETRY_AFTER, seconds.into());
        }
        response
    }
}
