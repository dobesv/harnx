// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{
    model::{ReviewAuthor, SubmittedReview},
    ReviewStore,
};
use crate::{
    error::{Error, Result},
    model::{Repository, ReviewTarget},
};
use axum::{
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::Serialize;

pub(super) const MACHINE_BYTES: usize = 64 * 1024;
impl ReviewStore {
    pub async fn submitted(
        &self,
        target: &ReviewTarget,
        repository: Repository,
        fallback_url: String,
    ) -> Result<SubmittedReview> {
        let ReviewTarget::Commit { head_sha, .. } = target else {
            return Err(Error::invalid(
                "machine review polling supports pushed commits only",
            ));
        };
        let version = self.read(target).await?;
        let mut result = SubmittedReview {
            repo: repository,
            head_sha: head_sha.clone(),
            review_exists: version.is_some(),
            ready: false,
            reviewers: Vec::new(),
            comments: Vec::new(),
            url: fallback_url,
            generation: None,
        };
        if let Some(version) = version {
            result.generation = Some(version.review.generation);
            result.url = version.review.url;
            for ready in version.review.reviewers.into_values() {
                // Validate the complete selection before exposing any of an author's ready feedback.
                let selected: Option<Vec<_>> = ready
                    .selected
                    .iter()
                    .map(|item| {
                        version
                            .review
                            .comments
                            .iter()
                            .find(|comment| {
                                comment.id == item.id
                                    && comment.content_version == item.content_version
                                    && same_author(&comment.author, &ready.author)
                            })
                            .cloned()
                    })
                    .collect();
                if let Some(comments) = selected {
                    result.comments.extend(comments);
                    result.reviewers.push(ready);
                }
            }
            result.ready = !result.reviewers.is_empty();
        }
        Ok(result)
    }
}
fn same_author(left: &ReviewAuthor, right: &ReviewAuthor) -> bool {
    match (left, right) {
        (
            ReviewAuthor::Github {
                github_user_id: left,
                ..
            },
            ReviewAuthor::Github {
                github_user_id: right,
                ..
            },
        ) => left == right,
        _ => false,
    }
}
pub(super) fn machine_json(value: &impl Serialize, url: &str) -> Result<Response> {
    let bytes = serde_json::to_vec(value).map_err(|_| Error::internal())?;
    if bytes.len() > MACHINE_BYTES {
        return Ok((StatusCode::PAYLOAD_TOO_LARGE, Json(serde_json::json!({"error":"review_output_too_large", "message":"submitted feedback exceeds 64 KiB; open review URL; no feedback was consumed", "url":url}))).into_response());
    }
    Ok(([(header::CONTENT_TYPE, "application/json")], bytes).into_response())
}
