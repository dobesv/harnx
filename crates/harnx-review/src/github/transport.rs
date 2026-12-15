// SPDX-License-Identifier: MIT OR Apache-2.0

use super::Github;
use crate::{
    error::{Error, Result},
    policy,
};
use futures_util::StreamExt;
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use url::Url;

mod rate_limit;

impl Github {
    pub(super) async fn send(
        &self,
        method: Method,
        mut url: Url,
        token: &str,
        json: Option<&serde_json::Value>,
    ) -> Result<(StatusCode, Vec<u8>)> {
        let mut redirects = 0;
        let response = loop {
            let request = self
                .client
                .request(method.clone(), url.clone())
                .bearer_auth(token)
                .header("Accept", "application/vnd.github+json")
                .header("X-GitHub-Api-Version", "2022-11-28");
            let request = match json {
                Some(body) => request.json(body),
                None => request,
            };
            let response = request.send().await.map_err(|_| Error::upstream())?;
            if method == Method::GET && response.status().is_redirection() {
                url = self.follow_api_redirect(&url, &response, redirects)?;
                redirects += 1;
                continue;
            }
            break response;
        };
        let status = response.status();
        let rate_limit = rate_limit::RateLimit::from_headers(response.headers());
        // Header evidence is sufficient even if GitHub's error body is oversized or unavailable.
        if let Some(error) = rate_limit.classify(status, &[]) {
            return Err(error);
        }
        let mut body = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| Error::upstream())?;
            if status == StatusCode::FORBIDDEN
                && body.len() + chunk.len() > rate_limit::ERROR_BODY_BYTES
            {
                // Incomplete evidence must not become a false repository denial.
                return Err(Error::upstream());
            }
            if body.len() + chunk.len() > policy::GITHUB_RESPONSE_BYTES {
                return Err(Error::limit("GitHub response exceeds 1 MiB"));
            }
            body.extend_from_slice(&chunk);
        }
        if let Some(error) = rate_limit.classify(status, &body) {
            return Err(error);
        }
        Ok((status, body))
    }

    fn follow_api_redirect(
        &self,
        url: &Url,
        response: &reqwest::Response,
        redirects: usize,
    ) -> Result<Url> {
        // Repository renames/transfers redirect. Never forward credentials to another origin.
        if redirects >= policy::GITHUB_REDIRECTS {
            return Err(Error::upstream());
        }
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(Error::upstream)?;
        let target = url.join(location).map_err(|_| Error::upstream())?;
        if target.origin() != self.endpoints.api.origin()
            || !target.username().is_empty()
            || target.password().is_some()
            || target.fragment().is_some()
        {
            return Err(Error::upstream());
        }
        Ok(target)
    }
}

pub(super) fn missing_commit_response(url: &Url, bytes: &[u8]) -> bool {
    let Some(segments) = url.path_segments() else {
        return false;
    };
    let segments: Vec<_> = segments.collect();
    let ["repos", _, _, "commits", reference] = segments.as_slice() else {
        return false;
    };
    let Ok(reference) = percent_encoding::percent_decode_str(reference).decode_utf8() else {
        return false;
    };
    #[derive(Deserialize)]
    struct Failure {
        message: String,
    }
    serde_json::from_slice::<Failure>(bytes)
        .is_ok_and(|failure| failure.message == format!("No commit found for SHA: {reference}"))
}

const NOT_FOUND_MESSAGE: &str = "repository or published ref unavailable";

/// GitHub's plain 404: the credential can't see the repository (or the path is gone).
pub(super) const fn repository_not_found() -> Error {
    Error::new(StatusCode::NOT_FOUND, "ref_unavailable", NOT_FOUND_MESSAGE)
}

/// A real HTTP 404, not a 422 "No commit found" that proves the repository is visible.
pub(super) fn is_repository_not_found(error: &Error) -> bool {
    error.status == StatusCode::NOT_FOUND
        && error.code == "ref_unavailable"
        && error.message == NOT_FOUND_MESSAGE
}

pub(super) fn decode_response<T: serde::de::DeserializeOwned>(
    status: StatusCode,
    url: &Url,
    bytes: &[u8],
) -> Result<T> {
    match status {
        StatusCode::OK => serde_json::from_slice(bytes).map_err(|_| Error::upstream()),
        StatusCode::UNAUTHORIZED => Err(Error::new(
            status,
            "authentication_required",
            "GitHub authorization expired or revoked",
        )),
        StatusCode::FORBIDDEN => Err(Error::forbidden()),
        StatusCode::UNPROCESSABLE_ENTITY if missing_commit_response(url, bytes) => Err(Error::new(
            StatusCode::NOT_FOUND,
            "ref_unavailable",
            "requested commit unavailable",
        )),
        StatusCode::NOT_FOUND => Err(repository_not_found()),
        StatusCode::CONFLICT => Err(Error::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "empty_repository",
            "repository has no reviewable published commit",
        )),
        _ => Err(Error::upstream()),
    }
}
