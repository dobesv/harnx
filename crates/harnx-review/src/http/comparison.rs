// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{bounded_json, AppState};
use crate::{
    error::Result,
    model::{CompareRequest, FileEntry, RepoName, ReviewTarget, Snapshot, Source},
};
use axum::{
    extract::{Query, State},
    http::HeaderMap,
    response::Response,
    Json,
};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
pub(super) struct CompareQuery {
    owner: String,
    repo: String,
    repo_id: Option<u64>,
    base: Option<String>,
    merge_base_sha: Option<String>,
    head: String,
    #[serde(default)]
    source: Source,
    base_label: Option<String>,
    head_label: Option<String>,
}
pub(super) async fn compare_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<CompareQuery>,
) -> Result<Response> {
    compare(
        state,
        headers,
        CompareRequest {
            repo: RepoName::new(&query.owner, &query.repo)?,
            repo_id: query.repo_id,
            base: query.base,
            merge_base_sha: query.merge_base_sha,
            head: query.head,
            source: query.source,
            base_label: query.base_label,
            head_label: query.head_label,
        },
    )
    .await
}
pub(super) async fn compare_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CompareRequest>,
) -> Result<Response> {
    compare(state, headers, request).await
}
async fn compare(state: AppState, headers: HeaderMap, request: CompareRequest) -> Result<Response> {
    request.validate()?;
    let id = state
        .access
        .browser_repository(&headers, &request.repo, Some(&request.head))
        .await?;
    let comparison = state.service.compare(request, id).await?;
    let review = match &state.reviews {
        Some(store) => Some(
            store
                .open_review(
                    &comparison.target,
                    &comparison.snapshot.repo,
                    &comparison.url,
                )
                .await
                .map(|review| review.rebased(&state.service.cache.config().public_base))?,
        ),
        None => None,
    };
    #[derive(Serialize)]
    struct OpenedComparison {
        #[serde(flatten)]
        comparison: crate::model::Comparison,
        review: Option<crate::reviews::model::ReviewVersion>,
    }
    bounded_json(&OpenedComparison { comparison, review })
}
pub(super) async fn snapshot_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(snapshot): Json<Snapshot>,
) -> Result<Response> {
    snapshot.validate_locator()?;
    let id = state
        .access
        .browser_repository(&headers, &snapshot.repo.name, Some(&snapshot.head_sha))
        .await?;
    let (_handle, files) = state.service.verified_snapshot(&snapshot, id).await?;
    #[derive(Serialize)]
    struct Verified {
        snapshot: Snapshot,
        target: ReviewTarget,
        files: Vec<FileEntry>,
    }
    bounded_json(&Verified {
        target: snapshot.review_target(),
        snapshot,
        files,
    })
}
