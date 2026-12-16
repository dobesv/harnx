// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{ReviewApi, ReviewRoute};
use crate::{
    auth::{machine::MachineScope, RepoAccess},
    error::{Error, Result},
    model::{CompareRequest, Repository},
    reviews::{
        idempotency::{self, Idempotency},
        model::{AddReply, ReviewAuthor, SetCompleted},
        projection::machine_json,
    },
};
use axum::{extract::State, http::HeaderMap, response::Response, Json};
use serde::Serialize;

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
    route: ReviewRoute,
    headers: HeaderMap,
) -> Result<Response> {
    let (repo, head) = super::super::validation::pushed_parts(&route.target)?;
    let (_, repository) = api
        .auth
        .machine_repository_id(&headers, repo, Some(head), MachineScope::Read)
        .await?;
    submitted_response(&api, &route, repository).await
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
    route: &ReviewRoute,
    repository: Repository,
) -> Result<Response> {
    let (_, head) = super::super::validation::target_parts(&route.target)?;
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
    let result = api
        .store
        .submitted(&route.target, repository, url.into())
        .await?;
    machine_json(&result, &result.url)
}
