// SPDX-License-Identifier: MIT OR Apache-2.0

//! Send-boundary hook. Every HTTP request the client makes, including installation lookup,
//! token minting and redirect hops, first asks the policy whether its bucket may send, and
//! then reports the response's rate-limit headers and classified outcome.

use crate::rate_limit::{RateLimit, Throttle};
use chrono::{DateTime, Utc};
use reqwest::StatusCode;

/// The rate-limit pool a request draws from, as GitHub accounts for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Bucket {
    /// The token backend (`Backend::Pat` / `Backend::PatFile`).
    Token,
    /// One App installation; stable across token refreshes.
    Installation(u64),
    /// JWT-signed App requests: installation lookup and token minting.
    App,
    /// A token the caller passed in (for example a browser user's), not the backend's.
    Supplied,
}

impl std::fmt::Display for Bucket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Token => f.write_str("token"),
            Self::Installation(id) => write!(f, "installation:{id}"),
            Self::App => f.write_str("app"),
            Self::Supplied => f.write_str("supplied"),
        }
    }
}

/// Returned by `before_send` to stop a request before it reaches the network.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Paused {
    pub resume_at: DateTime<Utc>,
}

/// What one HTTP response said about rate limits.
#[derive(Clone, Debug)]
pub struct ResponseRate {
    pub status: StatusCode,
    /// Parsed rate-limit headers.
    pub rate: RateLimit,
    /// `Some` when the response was classified as a primary or secondary rate limit, by
    /// its headers or its body. The request fails with `Error::RateLimited` in that case.
    pub throttle: Option<Throttle>,
}

pub trait RequestPolicy: Send + Sync {
    fn before_send(&self, _bucket: &Bucket) -> Result<(), Paused> {
        Ok(())
    }

    fn after_response(&self, _bucket: &Bucket, _response: &ResponseRate) {}
}

/// Default policy: never pauses, ignores responses.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopPolicy;

impl RequestPolicy for NoopPolicy {}
