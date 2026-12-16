// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::{
    client::Github,
    error::{Error, Result},
    installations::Credential,
    limits,
    policy::{Bucket, ResponseRate},
    rate_limit::{RateLimit, ERROR_BODY_BYTES},
};
use futures_util::StreamExt;
use reqwest::{
    header::{HeaderMap, HeaderValue, ETAG, IF_NONE_MATCH, LOCATION},
    Method, StatusCode,
};
use url::Url;

/// Per-request options. The defaults reproduce the client's behavior: no extra headers,
/// redirects as configured on the client, the client's body cap.
#[derive(Clone, Debug, Default)]
pub struct RequestOptions {
    /// Sent after the defaults, replacing any default header of the same name.
    pub headers: HeaderMap,
    /// Return a `304 Not Modified` as a response instead of treating it as a redirect.
    pub accept_not_modified: bool,
    /// Overrides the client's `follow_redirects`.
    pub follow_redirects: Option<bool>,
    /// Overrides the client's body cap.
    pub max_body_bytes: Option<usize>,
}

impl RequestOptions {
    /// Conditional GET: sends `If-None-Match` and accepts a `304`.
    pub fn if_none_match(etag: &str) -> Result<Self> {
        let value = HeaderValue::from_str(etag).map_err(|_| Error::Invalid("invalid ETag"))?;
        let mut headers = HeaderMap::new();
        headers.insert(IF_NONE_MATCH, value);
        Ok(Self {
            headers,
            accept_not_modified: true,
            ..Self::default()
        })
    }
}

pub struct GithubRequest<'a> {
    pub method: Method,
    pub url: Url,
    pub json: Option<&'a serde_json::Value>,
    pub options: RequestOptions,
}

impl GithubRequest<'_> {
    pub fn new(method: Method, url: Url) -> Self {
        Self {
            method,
            url,
            json: None,
            options: RequestOptions::default(),
        }
    }
}

/// A response that wasn't a rate limit. Callers decide what the status means.
#[derive(Debug)]
pub struct GithubResponse {
    pub status: StatusCode,
    /// The URL that answered, after any redirects.
    pub url: Url,
    pub headers: HeaderMap,
    pub rate: RateLimit,
    pub body: Vec<u8>,
}

impl GithubResponse {
    pub fn etag(&self) -> Option<&str> {
        self.headers.get(ETAG).and_then(|value| value.to_str().ok())
    }

    // qual:api — for conditional-request callers outside this crate.
    pub fn is_not_modified(&self) -> bool {
        self.status == StatusCode::NOT_MODIFIED
    }
}

// qual:allow(coupling, oi) reason: "The send boundary extends Github by concern, the way harnx-review split its client; client.rs holds the struct."
impl Github {
    /// Send with `credential`, accounted to its bucket.
    pub async fn send_with(
        &self,
        credential: &Credential,
        request: GithubRequest<'_>,
    ) -> Result<GithubResponse> {
        self.send(credential.bucket(), credential.secret().expose(), request)
            .await
    }

    /// Send one request. Rate limits (429, and 403s with rate-limit headers or messages)
    /// become `Error::RateLimited`; every other status is returned for the caller to decode.
    pub async fn send(
        &self,
        bucket: Bucket,
        token: &str,
        request: GithubRequest<'_>,
    ) -> Result<GithubResponse> {
        let GithubRequest {
            method,
            mut url,
            json,
            options,
        } = request;
        let follow = options.follow_redirects.unwrap_or(self.follow_redirects);
        let mut redirects = 0;
        let response = loop {
            self.policy
                .before_send(&bucket)
                .map_err(|paused| Error::Paused {
                    bucket,
                    resume_at: paused.resume_at,
                })?;
            let builder = self
                .client
                .request(method.clone(), url.clone())
                .bearer_auth(token)
                .header("Accept", "application/vnd.github+json")
                .header("X-GitHub-Api-Version", "2022-11-28")
                .headers(options.headers.clone());
            let builder = match json {
                Some(body) => builder.json(body),
                None => builder,
            };
            let response = builder
                .send()
                .await
                .map_err(|_| Error::Upstream("GitHub request failed"))?;
            let status = response.status();
            // As before this crate existed, only GET redirects are followed; a redirect
            // answering another method is returned to the caller.
            if !status.is_redirection()
                || (status == StatusCode::NOT_MODIFIED && options.accept_not_modified)
                || (follow && method != Method::GET)
            {
                break response;
            }
            self.report_redirect(bucket, status, response.headers());
            if !follow {
                return Err(Error::Redirect { status });
            }
            url = self.follow_api_redirect(&url, &response, redirects)?;
            redirects += 1;
        };
        let cap = options.max_body_bytes.unwrap_or(self.max_body_bytes);
        self.finish_response(bucket, url, response, cap).await
    }

    async fn finish_response(
        &self,
        bucket: Bucket,
        url: Url,
        response: reqwest::Response,
        cap: usize,
    ) -> Result<GithubResponse> {
        let status = response.status();
        let headers = response.headers().clone();
        let rate = RateLimit::from_headers(&headers);
        // Header evidence is sufficient even if GitHub's error body is oversized or unavailable.
        let by_headers = rate.classify(status, &[]);
        let body = match by_headers {
            Some(_) => Ok(Vec::new()),
            None => read_body(status, response, cap).await,
        };
        let throttle = by_headers.or_else(|| {
            body.as_ref()
                .ok()
                .and_then(|body| rate.classify(status, body))
        });
        self.policy.after_response(
            &bucket,
            &ResponseRate {
                status,
                rate: rate.clone(),
                throttle,
            },
        );
        if let Some(throttle) = throttle {
            return Err(Error::RateLimited(throttle));
        }
        Ok(GithubResponse {
            status,
            url,
            headers,
            rate,
            body: body?,
        })
    }

    /// A redirect hop is a request too; it is never a rate limit.
    fn report_redirect(&self, bucket: Bucket, status: StatusCode, headers: &HeaderMap) {
        self.policy.after_response(
            &bucket,
            &ResponseRate {
                status,
                rate: RateLimit::from_headers(headers),
                throttle: None,
            },
        );
    }

    fn follow_api_redirect(
        &self,
        url: &Url,
        response: &reqwest::Response,
        redirects: usize,
    ) -> Result<Url> {
        // Repository renames/transfers redirect. Never forward credentials to another origin.
        let refused = || Error::Upstream("GitHub redirect refused");
        if redirects >= limits::REDIRECTS {
            return Err(refused());
        }
        let location = response
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(refused)?;
        let target = url.join(location).map_err(|_| refused())?;
        if target.origin() != self.api.base_url().origin()
            || !target.username().is_empty()
            || target.password().is_some()
            || target.fragment().is_some()
        {
            return Err(refused());
        }
        Ok(target)
    }
}

async fn read_body(status: StatusCode, response: reqwest::Response, cap: usize) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| Error::Upstream("GitHub response interrupted"))?;
        if status == StatusCode::FORBIDDEN && body.len() + chunk.len() > ERROR_BODY_BYTES {
            // Incomplete evidence must not become a false repository denial.
            return Err(Error::Upstream("oversized GitHub error response"));
        }
        if body.len() + chunk.len() > cap {
            return Err(Error::BodyTooLarge { limit: cap });
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}
