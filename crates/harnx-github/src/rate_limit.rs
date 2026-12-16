// SPDX-License-Identifier: MIT OR Apache-2.0

use reqwest::{header::HeaderMap, StatusCode};
use serde::Deserialize;

/// Error bodies need only a bounded top-level message, never the full REST response budget.
pub(crate) const ERROR_BODY_BYTES: usize = 8 * 1024;
/// GitHub's documented minimum wait when no header says otherwise.
pub const DEFAULT_RETRY_SECONDS: u64 = 60;
const MAX_DECIMAL_DIGITS: usize = 20;

/// Rate-limit headers of one response.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RateLimit {
    /// `x-ratelimit-remaining`, when present and well-formed.
    pub remaining: Option<u64>,
    /// `x-ratelimit-reset` as a Unix epoch second, when present and well-formed.
    pub reset_at: Option<u64>,
    /// `Retry-After` in seconds, when present and well-formed.
    pub retry_after: Option<u64>,
    primary: bool,
    retry_header: bool,
}

/// Where a throttle's wait came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitSource {
    /// The `Retry-After` header.
    RetryAfter,
    /// `x-ratelimit-reset` on an exhausted primary limit.
    Reset,
    /// Neither header was usable: GitHub's documented 60-second minimum.
    Default,
}

impl WaitSource {
    // qual:api — for request policies outside this crate.
    pub fn from_header(self) -> bool {
        self != Self::Default
    }
}

/// A response GitHub sent because of a primary or secondary rate limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Throttle {
    /// Never below 1.
    pub retry_after_seconds: u64,
    pub source: WaitSource,
}

impl RateLimit {
    pub fn from_headers(headers: &HeaderMap) -> Self {
        Self {
            primary: headers
                .get("x-ratelimit-remaining")
                .is_some_and(|value| value.as_bytes() == b"0"),
            remaining: decimal_header(headers, "x-ratelimit-remaining"),
            retry_after: decimal_header(headers, "retry-after"),
            reset_at: decimal_header(headers, "x-ratelimit-reset"),
            retry_header: headers.contains_key("retry-after"),
        }
    }

    /// Classify a response: only 403 and 429 can be rate limits. Pass an empty body to
    /// classify by headers alone.
    pub fn classify(&self, status: StatusCode, body: &[u8]) -> Option<Throttle> {
        if status != StatusCode::FORBIDDEN && status != StatusCode::TOO_MANY_REQUESTS {
            return None;
        }
        if status == StatusCode::TOO_MANY_REQUESTS
            || self.primary
            || self.retry_header
            || rate_limit_message(body)
        {
            Some(self.throttle())
        } else {
            None
        }
    }

    fn throttle(&self) -> Throttle {
        // GitHub documents Retry-After first, then the primary reset epoch, else >=1 minute.
        // Do not clamp a valid hint downward: that would invite requests before GitHub permits them.
        let (seconds, source) = if let Some(seconds) = self.retry_after {
            (seconds, WaitSource::RetryAfter)
        } else if let Some(reset) = self.reset_at.filter(|_| self.primary) {
            let now = chrono::Utc::now().timestamp().max(0) as u64;
            (reset.saturating_sub(now), WaitSource::Reset)
        } else {
            (DEFAULT_RETRY_SECONDS, WaitSource::Default)
        };
        Throttle {
            retry_after_seconds: seconds.max(1),
            source,
        }
    }
}

fn decimal_header(headers: &HeaderMap, name: &str) -> Option<u64> {
    let value = headers.get(name)?.as_bytes();
    if value.is_empty() || value.len() > MAX_DECIMAL_DIGITS || !value.iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    std::str::from_utf8(value).ok()?.parse().ok()
}

fn rate_limit_message(bytes: &[u8]) -> bool {
    if bytes.len() > ERROR_BODY_BYTES {
        return false;
    }
    #[derive(Deserialize)]
    struct Failure {
        message: String,
    }
    serde_json::from_slice::<Failure>(bytes).is_ok_and(|failure| {
        let message = failure.message.to_ascii_lowercase();
        message.contains("secondary rate limit") || message.starts_with("api rate limit exceeded")
    })
}

#[cfg(test)]
mod tests;
