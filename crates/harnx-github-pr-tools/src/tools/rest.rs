// SPDX-License-Identifier: MIT OR Apache-2.0

//! GitHub REST reads for the read tools: one credential per call, redirects followed only
//! within the API origin (the client's policy), `page=1,2,…` paging with a page cap, and
//! the error codes callers see.

use super::{fail, GithubAccess};
use crate::{
    pr_ref::PrRef,
    watch::{
        clock::{later, seconds_delay},
        ignoring_low_remaining_pauses, LIST_BODY_CAP_BYTES,
    },
};
use chrono::{DateTime, Utc};
use harnx_github::{
    Credential, Error as GithubError, Github, GithubRequest, GithubResponse, RequestOptions,
    RetryableError, WaitSource,
};
use harnx_toolset::ToolInvokeError;
use reqwest::{
    header::{HeaderMap, HeaderValue, ACCEPT},
    Method, StatusCode,
};
use serde_json::Value;
use std::{future::Future, sync::Arc};
use url::Url;

const PAGE_SIZES: [u32; 4] = [100, 50, 25, 10];

/// The REST API version the pull request artifact endpoints (public preview) need.
pub(super) const ARTIFACTS_API_VERSION: &str = "2026-03-10";
const API_VERSION_HEADER: &str = "x-github-api-version";

/// A failed read.
#[derive(Debug)]
pub(super) enum ApiError {
    Github(GithubError),
    /// A status the read can't use.
    Status {
        status: StatusCode,
        url: Url,
    },
    Malformed(String),
    /// A failure already worded for the caller (`code: message`).
    Refused(String),
}

// qual:allow(dry, boilerplate) reason: "`?` on harnx_github results needs this; a derive dependency for one variant is more than the impl."
impl From<GithubError> for ApiError {
    fn from(error: GithubError) -> Self {
        Self::Github(error)
    }
}

impl RetryableError for ApiError {
    fn is_unauthorized(&self) -> bool {
        matches!(self, Self::Github(GithubError::Unauthorized))
    }

    fn is_repository_not_found(&self) -> bool {
        matches!(self, Self::Github(GithubError::NotFound))
    }
}

/// A paged list: every item read, the raw first page, and whether the page cap stopped it.
#[derive(Debug, Default)]
pub(super) struct Paged {
    pub first: Value,
    pub items: Vec<Value>,
    pub capped: bool,
}

/// Reads with one credential.
pub(super) struct Api {
    github: Arc<Github>,
    credential: Credential,
    /// Send `ARTIFACTS_API_VERSION` and hand a 404 back as a status: on the artifact
    /// endpoints it means "no artifacts here", not an unreadable repository.
    artifacts: bool,
}

impl Api {
    /// This API for the artifact endpoints.
    pub(super) fn artifacts(&self) -> Self {
        Self {
            github: Arc::clone(&self.github),
            credential: self.credential.clone(),
            artifacts: true,
        }
    }

    /// The credential's token, for a download that must authenticate like the API.
    pub(super) fn token(&self) -> &str {
        self.credential.secret().expose()
    }

    pub(super) fn url(&self, pr: &PrRef, tail: &[&str]) -> Url {
        let mut segments = vec!["repos", pr.owner.as_str(), pr.repo.as_str()];
        segments.extend_from_slice(tail);
        self.github.api_url(&segments)
    }

    /// GET `url`. 401, 403 and 404 become errors; other statuses are the caller's.
    pub(super) async fn get(
        &self,
        url: Url,
        accept: Option<&'static str>,
        max_body_bytes: usize,
    ) -> Result<GithubResponse, ApiError> {
        let request = GithubRequest {
            options: self.options(accept, max_body_bytes),
            ..GithubRequest::new(Method::GET, url)
        };
        let response = self.github.send_with(&self.credential, request).await?;
        self.checked(response)
    }

    /// Read options, with the artifacts API version when this client reads artifacts.
    fn options(&self, accept: Option<&'static str>, max_body_bytes: usize) -> RequestOptions {
        let mut options = read_options(accept, max_body_bytes);
        if self.artifacts {
            options.headers.insert(
                API_VERSION_HEADER,
                HeaderValue::from_static(ARTIFACTS_API_VERSION),
            );
        }
        options
    }

    /// 401, 403 and 404 as errors, except an artifacts 404, which callers name themselves.
    fn checked(&self, response: GithubResponse) -> Result<GithubResponse, ApiError> {
        if self.artifacts && response.status == StatusCode::NOT_FOUND {
            return Ok(response);
        }
        refused(response)
    }

    /// Send `body` as JSON with `method` (a write). Only a 401 becomes an error, so
    /// `with_credential` can retry with a fresh token (GitHub applied nothing); every
    /// other status is the caller's. Redirects are returned, never followed.
    pub(super) async fn write(
        &self,
        method: Method,
        url: Url,
        body: &Value,
    ) -> Result<GithubResponse, ApiError> {
        let request = GithubRequest {
            json: Some(body),
            options: self.options(None, LIST_BODY_CAP_BYTES),
            ..GithubRequest::new(method, url)
        };
        let response = self.github.send_with(&self.credential, request).await?;
        unauthorized(response)
    }

    /// GET `url` as JSON; any non-success status is an error.
    pub(super) async fn json(&self, url: Url) -> Result<Value, ApiError> {
        let response = self.get(url, None, LIST_BODY_CAP_BYTES).await?;
        decode(response)
    }

    /// Every item of the list at `base` (under `field` for an envelope), up to `max_pages`.
    pub(super) async fn paged(
        &self,
        base: &Url,
        field: Option<&str>,
        max_pages: u32,
    ) -> Result<Paged, ApiError> {
        self.paged_by(base, field, max_pages, &PAGE_SIZES).await
    }

    /// `paged`, trying each of `page_sizes` in turn while a page is too large.
    pub(super) async fn paged_by(
        &self,
        base: &Url,
        field: Option<&str>,
        max_pages: u32,
        page_sizes: &[u32],
    ) -> Result<Paged, ApiError> {
        let mut last = None;
        for &per_page in page_sizes {
            match self.pages(base, field, per_page, max_pages).await {
                Err(error @ ApiError::Github(GithubError::BodyTooLarge { .. })) => {
                    last = Some(error);
                }
                result => return result,
            }
        }
        Err(last.unwrap_or(ApiError::Malformed(format!("{base}: no page size fits"))))
    }

    async fn pages(
        &self,
        base: &Url,
        field: Option<&str>,
        per_page: u32,
        max_pages: u32,
    ) -> Result<Paged, ApiError> {
        let mut paged = Paged::default();
        for page in 1..=max_pages {
            let mut url = base.clone();
            url.query_pairs_mut()
                .append_pair("per_page", &per_page.to_string())
                .append_pair("page", &page.to_string());
            let mut body = self.json(url).await?;
            let batch = match field {
                Some(field) => body[field].take(),
                None => body.take(),
            };
            let Value::Array(batch) = batch else {
                return Err(ApiError::Malformed(format!(
                    "{base} page {page} is not a list"
                )));
            };
            let full = batch.len() >= per_page as usize;
            if page == 1 {
                paged.first = body;
            }
            paged.items.extend(batch);
            if !full {
                return Ok(paged);
            }
        }
        paged.capped = true;
        Ok(paged)
    }
}

/// Options for a read: redirects within the API origin, `max_body_bytes`, and `accept`.
fn read_options(accept: Option<&'static str>, max_body_bytes: usize) -> RequestOptions {
    let mut headers = HeaderMap::new();
    if let Some(accept) = accept {
        headers.insert(ACCEPT, HeaderValue::from_static(accept));
    }
    RequestOptions {
        headers,
        follow_redirects: Some(true),
        max_body_bytes: Some(max_body_bytes),
        ..RequestOptions::default()
    }
}

/// 401, 403 and 404 as errors (so credential retry sees them); other statuses pass.
fn refused(response: GithubResponse) -> Result<GithubResponse, ApiError> {
    match response.status {
        StatusCode::UNAUTHORIZED => Err(GithubError::Unauthorized.into()),
        StatusCode::FORBIDDEN => Err(GithubError::Forbidden.into()),
        StatusCode::NOT_FOUND => Err(GithubError::NotFound.into()),
        _ => Ok(response),
    }
}

fn decode(response: GithubResponse) -> Result<Value, ApiError> {
    if !response.status.is_success() {
        return Err(ApiError::Status {
            status: response.status,
            url: response.url,
        });
    }
    serde_json::from_slice(&response.body).map_err(|error| {
        ApiError::Malformed(format!("malformed body from {}: {error}", response.url))
    })
}

/// Run `read` with a credential for `pr`'s repository. Agent-initiated, so it ignores the
/// poller's low-remaining pauses and honors only rate-limit pauses.
pub(super) async fn with_api<T, F, Fut>(
    access: &GithubAccess,
    pr: &PrRef,
    now: DateTime<Utc>,
    read: F,
) -> Result<T, ToolInvokeError>
where
    F: Fn(Api) -> Fut,
    Fut: Future<Output = Result<T, ApiError>>,
{
    let github = &access.github;
    let operation = |credential| {
        read(Api {
            github: Arc::clone(github),
            credential,
            artifacts: false,
        })
    };
    ignoring_low_remaining_pauses(github.with_credential(None, pr.repo_context(), operation))
        .await
        .map_err(|error| api_error(access, error, now))
}

fn api_error(access: &GithubAccess, error: ApiError, now: DateTime<Utc>) -> ToolInvokeError {
    match error {
        ApiError::Github(error) => github_error(access, error, now),
        ApiError::Status { status, url } if status.is_client_error() => fail(format!(
            "github_request_failed: GitHub answered {status} for {url}"
        )),
        ApiError::Status { status, url } => fail(format!(
            "github_unavailable: GitHub answered {status} for {url}"
        )),
        ApiError::Malformed(message) => fail(format!("github_unavailable: {message}")),
        ApiError::Refused(message) => fail(message),
    }
}

/// The error a caller sees for a failed GitHub request.
pub(super) fn github_error(
    access: &GithubAccess,
    error: GithubError,
    now: DateTime<Utc>,
) -> ToolInvokeError {
    match error {
        GithubError::Paused { resume_at, .. } => rate_limited(resume_at),
        // The pause the policy set from this response, which also counts repeated hits.
        GithubError::RateLimited(throttle) => {
            let resume_at = access
                .policy
                .latest_hard_pause()
                .unwrap_or_else(|| later(now, seconds_delay(throttle.retry_after_seconds)));
            match throttle.source {
                WaitSource::RetryAfter => fail(format!(
                    "rate_limited: GitHub requests are paused until {resume_at}; try again after that (Retry-After: {} seconds)",
                    throttle.retry_after_seconds
                )),
                _ => rate_limited(resume_at),
            }
        }
        GithubError::Unauthorized | GithubError::Forbidden | GithubError::NotFound => fail(
            format!("pr_not_accessible: the configured GitHub credentials can't read this repository: {error}"),
        ),
        other => fail(format!("github_unavailable: {other}")),
    }
}

pub(super) fn rate_limited(resume_at: DateTime<Utc>) -> ToolInvokeError {
    fail(format!(
        "rate_limited: GitHub requests are paused until {resume_at}; try again after that"
    ))
}

/// A 401 as an error (the credential retry's signal); any other response as is.
fn unauthorized(response: GithubResponse) -> Result<GithubResponse, ApiError> {
    if response.status == StatusCode::UNAUTHORIZED {
        return Err(GithubError::Unauthorized.into());
    }
    Ok(response)
}
