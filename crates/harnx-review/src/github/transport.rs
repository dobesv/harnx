// SPDX-License-Identifier: MIT OR Apache-2.0

use super::Github;
use crate::error::{Error, Result};
use harnx_github::{Credential, GithubRequest};
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use url::Url;

impl Github {
    /// One request through the shared client with its default options: GET redirects
    /// followed within the API origin, 1 MiB body cap, rate limits as errors.
    pub(super) async fn send(
        &self,
        method: Method,
        url: Url,
        credential: &Credential,
        json: Option<&serde_json::Value>,
    ) -> Result<(StatusCode, Vec<u8>)> {
        let mut request = GithubRequest::new(method, url);
        request.json = json;
        let response = self.core.send_with(credential, request).await?;
        Ok((response.status, response.body))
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

/// Compare answers 404 "No common ancestor between A and B." for unrelated histories. That is
/// a property of the commits, not a hidden repository, so it must not look like one.
pub(super) fn no_common_ancestor_response(url: &Url, bytes: &[u8]) -> bool {
    let Some(segments) = url.path_segments() else {
        return false;
    };
    let segments: Vec<_> = segments.collect();
    let ["repos", _, _, "compare", _] = segments.as_slice() else {
        return false;
    };
    #[derive(Deserialize)]
    struct Failure {
        message: String,
    }
    serde_json::from_slice::<Failure>(bytes)
        .is_ok_and(|failure| failure.message.starts_with("No common ancestor between "))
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

pub(super) const fn unauthorized() -> Error {
    Error::new(
        StatusCode::UNAUTHORIZED,
        "authentication_required",
        "GitHub authorization expired or revoked",
    )
}

pub(super) fn decode_response<T: serde::de::DeserializeOwned>(
    status: StatusCode,
    url: &Url,
    bytes: &[u8],
) -> Result<T> {
    match status {
        StatusCode::OK => serde_json::from_slice(bytes).map_err(|_| Error::upstream()),
        StatusCode::UNAUTHORIZED => Err(unauthorized()),
        StatusCode::FORBIDDEN => Err(Error::forbidden()),
        StatusCode::UNPROCESSABLE_ENTITY if missing_commit_response(url, bytes) => Err(Error::new(
            StatusCode::NOT_FOUND,
            "ref_unavailable",
            "requested commit unavailable",
        )),
        // Same error the local path gives when `git merge-base` finds nothing.
        StatusCode::NOT_FOUND if no_common_ancestor_response(url, bytes) => {
            Err(Error::invalid("commits have no merge base"))
        }
        StatusCode::NOT_FOUND => Err(repository_not_found()),
        StatusCode::CONFLICT => Err(Error::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "empty_repository",
            "repository has no reviewable published commit",
        )),
        _ => Err(Error::upstream()),
    }
}
