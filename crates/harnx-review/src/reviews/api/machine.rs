// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{ReviewApi, ReviewRoute};
use crate::{
    auth::{machine::MachineScope, RepoAccess},
    error::{Error, Result},
    model::{CompareRequest, Repository, ReviewTarget},
    reviews::{
        feedback::{read_machine_feedback, FeedbackQuery},
        idempotency::{self, Idempotency},
        model::{AddReply, ReviewAuthor, SetCompleted},
        projection::machine_json,
    },
};
use axum::{
    extract::{Path, Query, State},
    http::HeaderMap,
    response::Response,
    Json,
};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MachineFeedbackQuery {
    source: Option<crate::model::Source>,
    generation: Option<String>,
    revision: Option<u64>,
    comment_id: Option<String>,
    byte_offset: Option<usize>,
}

pub(super) async fn url(
    State(api): State<ReviewApi>,
    headers: HeaderMap,
    Json(request): Json<CompareRequest>,
) -> Result<Response> {
    request.validate()?;
    if request.source != crate::model::Source::Github || request.head == "WORKTREE" {
        return Err(Error::invalid(
            "machine URL supports pushed GitHub comparisons only",
        ));
    }
    let (_, proof) = api
        .auth
        .machine_repository_lookup(
            &headers,
            &request.repo,
            Some(&request.head),
            MachineScope::Read,
        )
        .await?;
    let comparison = api
        .service
        .compare_with(request, RepoAccess::Proven(&proof))
        .await?;
    let repository = proof.repository().clone();
    let review = api
        .store
        .open_review(&comparison.target, &repository, &comparison.url)
        .await?;
    #[derive(Serialize)]
    struct ReviewUrl {
        repo: Repository,
        head_sha: String,
        url: String,
        generation: String,
    }
    let result = ReviewUrl {
        repo: repository,
        head_sha: comparison.snapshot.head_sha,
        url: comparison.url,
        generation: review.review.generation,
    };
    machine_json(&result, &result.url)
}
pub(super) async fn read(
    State(api): State<ReviewApi>,
    Path((repo_id, head_sha)): Path<(u64, String)>,
    headers: HeaderMap,
    Query(query): Query<MachineFeedbackQuery>,
) -> Result<Response> {
    if query
        .source
        .is_some_and(|source| source != crate::model::Source::Github)
    {
        return Err(Error::invalid(
            "machine feedback supports pushed GitHub comparisons only",
        ));
    }
    let query = FeedbackQuery {
        generation: query.generation,
        revision: query.revision,
        comment_id: query.comment_id,
        byte_offset: query.byte_offset,
    };
    let target = ReviewTarget::Commit { repo_id, head_sha };
    let (repo, head) = super::super::validation::pushed_parts(&target)?;
    let (_, repository) = api
        .auth
        .machine_repository_id(&headers, repo, Some(head), MachineScope::Read)
        .await?;
    submitted_response(&api, &target, repository, &query).await
}
pub(super) async fn reply(
    State(api): State<ReviewApi>,
    route: ReviewRoute,
    headers: HeaderMap,
    Json(request): Json<AddReply>,
) -> Result<Response> {
    let (repo, head) = super::super::validation::pushed_parts(&route.target)?;
    let key = idempotency::header(&headers)?;
    let (actor, _) = api
        .auth
        .machine_repository_id(&headers, repo, Some(head), MachineScope::Reply)
        .await?;
    let actor = ReviewAuthor::Machine {
        principal: actor.principal,
    };
    let comment = route.comment()?;
    let idempotency = key
        .map(|key| Idempotency::reply(&actor, comment, key, &request.body))
        .transpose()?;
    api.store
        .reply_submitted(
            &route.target,
            &actor,
            comment,
            &request,
            idempotency.as_ref(),
        )
        .await?;
    // Mutation success never returns the shared document (which can contain unsubmitted human text).
    machine_json(&serde_json::json!({"ok":true}), "")
}
pub(super) async fn complete(
    State(api): State<ReviewApi>,
    route: ReviewRoute,
    headers: HeaderMap,
    Json(request): Json<SetCompleted>,
) -> Result<Response> {
    let (repo, head) = super::super::validation::pushed_parts(&route.target)?;
    api.auth
        .machine_repository_id(&headers, repo, Some(head), MachineScope::Resolve)
        .await?;
    api.store
        .complete_submitted(&route.target, route.comment()?, &request)
        .await?;
    machine_json(&serde_json::json!({"ok":true}), "")
}
async fn submitted_response(
    api: &ReviewApi,
    target: &ReviewTarget,
    repository: Repository,
    query: &FeedbackQuery,
) -> Result<Response> {
    let (_, head) = super::super::validation::target_parts(target)?;
    let mut url = api.service.cache.config().public_base.clone();
    url.path_segments_mut()
        .map_err(|_| Error::internal())?
        .pop_if_empty()
        .extend([
            &repository.name.owner,
            &repository.name.name,
            "compare",
            head,
        ]);
    url.query_pairs_mut()
        .append_pair("repo_id", &repository.id.to_string());
    let stored = api.store.read(target).await?;
    let fallback =
        super::super::projection::submitted_projection(None, repository, head, url.into());
    let result = read_machine_feedback(
        target,
        stored.as_ref(),
        serde_json::to_value(fallback).map_err(|_| Error::internal())?,
        query,
    )?;
    machine_json(&result, result["url"].as_str().unwrap_or_default())
}
