// SPDX-License-Identifier: MIT OR Apache-2.0

use super::model::{ReviewAuthor, ReviewComment, ReviewVersion, ReviewerReady, SubmittedReview};
use super::ReviewStore;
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

pub(crate) const MACHINE_BYTES: usize = 64 * 1024;
impl ReviewStore {
    // qual:api — Retain the public store projection API; bounded tool/HTTP reads use feedback::read_feedback.
    pub async fn submitted(
        &self,
        target: &ReviewTarget,
        repository: Repository,
        fallback_url: String,
    ) -> Result<SubmittedReview> {
        let (_, head_sha) = super::validation::pushed_parts(target)?;
        let version = self.read(target).await?;
        Ok(submitted_projection(
            version,
            repository,
            head_sha,
            fallback_url,
        ))
    }
}

/// The ready feedback in `version`, or an empty result when there is no review. Runs on a
/// document already in memory, so submit delivery can project the exact revision it committed.
pub(crate) fn submitted_projection(
    version: Option<ReviewVersion>,
    repository: Repository,
    head_sha: &str,
    fallback_url: String,
) -> SubmittedReview {
    let mut result = SubmittedReview {
        repo: repository,
        head_sha: head_sha.to_owned(),
        review_exists: version.is_some(),
        ready: false,
        reviewers: Vec::new(),
        comments: Vec::new(),
        url: fallback_url,
        generation: None,
    };
    if let Some(version) = version {
        let (reviewers, comments) = submitted_feedback(&version);
        result.generation = Some(version.review.generation);
        result.url = version.review.url;
        result.reviewers = reviewers;
        result.comments = comments;
        result.ready = !result.reviewers.is_empty();
    }
    result
}

/// Each reviewer whose whole ready selection resolves, with the comments it selects, in
/// reviewer order. Shared by pushed-head and plan submit delivery.
pub(crate) fn submitted_feedback(
    version: &ReviewVersion,
) -> (Vec<ReviewerReady>, Vec<ReviewComment>) {
    let mut reviewers = Vec::new();
    let mut comments = Vec::new();
    for ready in version.review.reviewers.values() {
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
        if let Some(selected) = selected {
            comments.extend(selected);
            reviewers.push(ready.clone());
        }
    }
    (reviewers, comments)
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
        return Ok((StatusCode::PAYLOAD_TOO_LARGE, Json(serde_json::json!({"error":"review_output_too_large", "message":"response exceeds 64 KiB; request feedback pages with byte_offset=0; no feedback was consumed", "url":url}))).into_response());
    }
    Ok(([(header::CONTENT_TYPE, "application/json")], bytes).into_response())
}
