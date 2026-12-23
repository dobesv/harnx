// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::{policy::Bucket, rate_limit::Throttle};
use chrono::{DateTime, Utc};
use reqwest::StatusCode;

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Failures of the shared client. Messages are fixed strings: no token, URL or response
/// body ever reaches them, so callers can show them to users.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Credential material failed validation.
    #[error("{0}")]
    Invalid(&'static str),
    /// GitHub or the credential setup failed in a way the caller can't fix: transport
    /// failure, unreadable key or token file, unexpected status, malformed body.
    #[error("GitHub request failed: {0}")]
    Upstream(&'static str),
    /// The credential was rejected (HTTP 401). Produced by callers that decode responses;
    /// `with_credential` retries once after evicting the token, then returns it.
    #[error("GitHub authorization expired or revoked")]
    Unauthorized,
    /// GitHub accepted the credential but refused the access (HTTP 403). Produced by callers
    /// that decode responses.
    #[error("GitHub access denied")]
    Forbidden,
    /// The App isn't installed on the repository, or the repository is invisible to it.
    #[error("repository unavailable")]
    NotFound,
    /// The response body exceeded the request's byte cap.
    #[error("GitHub response exceeds {limit} bytes")]
    BodyTooLarge { limit: usize },
    /// GitHub reported a primary or secondary rate limit.
    #[error("GitHub rate limit; retry after {} seconds", .0.retry_after_seconds)]
    RateLimited(Throttle),
    /// The request policy paused this bucket; nothing was sent.
    #[error("GitHub requests paused for bucket {bucket}")]
    Paused {
        bucket: Bucket,
        resume_at: DateTime<Utc>,
    },
    /// A redirect the request didn't allow (`follow_redirects: false`).
    #[error("GitHub answered with redirect {status}")]
    Redirect { status: StatusCode },
}
