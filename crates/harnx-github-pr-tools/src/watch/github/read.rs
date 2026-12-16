// SPDX-License-Identifier: MIT OR Apache-2.0

//! One conditional GET: tick memo first, then `If-None-Match` with the cached ETag.

use super::cache::{Body, EtagCache, PageKey, Tick};
use harnx_github::{
    Bucket, Credential, Error, Github, GithubRequest, RequestOptions, RetryableError,
};
use reqwest::{Method, StatusCode};
use std::sync::Arc;
use url::Url;

/// Largest response body the watcher accepts for one page.
pub const LIST_BODY_CAP_BYTES: usize = 8 * 1024 * 1024;

/// Why a read failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub(super) enum ReadError {
    #[error("GitHub authorization expired or revoked")]
    Unauthorized,
    #[error("GitHub access denied")]
    Forbidden,
    #[error("pull request or repository not found")]
    NotFound,
    #[error("{0}")]
    Transient(String),
    /// A failure retrying won't fix: a 4xx such as 422, a body that doesn't decode, a
    /// list past the page limit.
    #[error("{0}")]
    Permanent(String),
    #[error("response over {LIST_BODY_CAP_BYTES} bytes from {0}")]
    TooLarge(String),
    #[error("GitHub rate limit in bucket {0}")]
    RateLimited(Bucket),
    #[error("GitHub requests paused for bucket {bucket}")]
    Paused {
        bucket: Bucket,
        resume_at: chrono::DateTime<chrono::Utc>,
    },
}

impl From<Error> for ReadError {
    /// Errors from `with_credential`'s own requests (installation lookup, token mint),
    /// which are JWT requests in the `app` bucket.
    fn from(error: Error) -> Self {
        sent(error, Bucket::App, "")
    }
}

impl RetryableError for ReadError {
    fn is_unauthorized(&self) -> bool {
        matches!(self, Self::Unauthorized)
    }

    fn is_repository_not_found(&self) -> bool {
        matches!(self, Self::NotFound)
    }
}

/// Map an error from a request sent in `bucket`.
fn sent(error: Error, bucket: Bucket, url: &str) -> ReadError {
    match error {
        Error::Unauthorized => ReadError::Unauthorized,
        Error::Forbidden => ReadError::Forbidden,
        Error::NotFound => ReadError::NotFound,
        Error::RateLimited(_) => ReadError::RateLimited(bucket),
        Error::Paused { bucket, resume_at } => ReadError::Paused { bucket, resume_at },
        Error::BodyTooLarge { .. } => ReadError::TooLarge(url.to_owned()),
        other => ReadError::Transient(format!("{other} {url}").trim_end().to_owned()),
    }
}

/// The error for a list response GitHub refused with `status`.
fn refused(status: StatusCode, url: &str) -> ReadError {
    match status {
        StatusCode::UNAUTHORIZED => ReadError::Unauthorized,
        StatusCode::FORBIDDEN => ReadError::Forbidden,
        StatusCode::NOT_FOUND => ReadError::NotFound,
        status if permanent(status) => ReadError::Permanent(format!("{status} from {url}")),
        status => ReadError::Transient(format!("{status} from {url}")),
    }
}

/// A client error other than a timeout or a rate limit: asking again gets the same answer.
fn permanent(status: StatusCode) -> bool {
    status.is_client_error()
        && status != StatusCode::REQUEST_TIMEOUT
        && status != StatusCode::TOO_MANY_REQUESTS
}

/// Sends the watcher's reads.
pub(super) struct Reader {
    pub github: Arc<Github>,
    cache: EtagCache,
}

impl Reader {
    pub(super) fn new(github: Arc<Github>) -> Self {
        Self {
            github,
            cache: EtagCache::default(),
        }
    }

    /// The body at `url`, from this wake's memo or GitHub (a `304` answered from cache).
    pub(super) async fn read(
        &self,
        tick: &Tick,
        credential: &Credential,
        url: Url,
    ) -> Result<Body, ReadError> {
        let key = PageKey {
            bucket: credential.bucket(),
            url: url.to_string(),
        };
        if let Some(result) = tick.recall(&key) {
            return result;
        }
        let result = self.request(credential, &key, url).await;
        tick.remember(key, &result);
        result
    }

    async fn request(
        &self,
        credential: &Credential,
        key: &PageKey,
        url: Url,
    ) -> Result<Body, ReadError> {
        let cached = self.cache.lookup(key);
        let mut options = cached
            .as_ref()
            .map_or_else(
                || Ok(RequestOptions::default()),
                |(etag, _)| RequestOptions::if_none_match(etag),
            )
            .map_err(|e| sent(e, key.bucket, &key.url))?;
        options.max_body_bytes = Some(LIST_BODY_CAP_BYTES);
        let mut request = GithubRequest::new(Method::GET, url);
        request.options = options;
        let response = self
            .github
            .send_with(credential, request)
            .await
            .map_err(|e| sent(e, key.bucket, &key.url))?;
        let etag = response.etag().map(str::to_owned);
        match response.status {
            StatusCode::OK => Ok(self.keep(key, etag, response.body)),
            StatusCode::NOT_MODIFIED => cached.map(|(_, body)| body).ok_or_else(|| {
                ReadError::Transient(format!("304 without a cached body for {}", key.url))
            }),
            status => Err(refused(status, &key.url)),
        }
    }

    fn keep(&self, key: &PageKey, etag: Option<String>, body: Vec<u8>) -> Body {
        let body = Arc::new(body);
        let _ = etag.map(|etag| self.cache.store(key.clone(), etag, body.clone()));
        body
    }
}
