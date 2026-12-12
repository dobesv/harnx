// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::error::Error;
use reqwest::{header::HeaderMap, StatusCode};
use serde::Deserialize;

/// Error bodies need only a bounded top-level message, never the full REST response budget.
pub(super) const ERROR_BODY_BYTES: usize = 8 * 1024;
const DEFAULT_RETRY_SECONDS: u64 = 60;
const MAX_DECIMAL_DIGITS: usize = 20;

pub(super) struct RateLimit {
    primary: bool,
    retry_after: Option<u64>,
    reset_at: Option<u64>,
    retry_header: bool,
}

impl RateLimit {
    pub(super) fn from_headers(headers: &HeaderMap) -> Self {
        Self {
            primary: headers
                .get("x-ratelimit-remaining")
                .is_some_and(|value| value.as_bytes() == b"0"),
            retry_after: decimal_header(headers, "retry-after"),
            reset_at: decimal_header(headers, "x-ratelimit-reset"),
            retry_header: headers.contains_key("retry-after"),
        }
    }

    pub(super) fn classify(&self, status: StatusCode, bytes: &[u8]) -> Option<Error> {
        if status != StatusCode::FORBIDDEN && status != StatusCode::TOO_MANY_REQUESTS {
            return None;
        }
        if status == StatusCode::TOO_MANY_REQUESTS
            || self.primary
            || self.retry_header
            || rate_limit_message(bytes)
        {
            Some(Error::rate_limited(self.retry_seconds()))
        } else {
            None
        }
    }

    fn retry_seconds(&self) -> u64 {
        // GitHub documents Retry-After first, then the primary reset epoch, else >=1 minute.
        // Do not clamp a valid hint downward: that would invite requests before GitHub permits them.
        self.retry_after
            .or_else(|| {
                self.reset_at
                    .filter(|_| self.primary)
                    .map(|reset| reset.saturating_sub(chrono::Utc::now().timestamp().max(0) as u64))
            })
            .unwrap_or(DEFAULT_RETRY_SECONDS)
            .max(1)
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
