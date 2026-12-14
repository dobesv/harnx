// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{ReviewApi, ReviewRoute};
use crate::{
    error::{Error, Result},
    http::bounded_json,
    reviews::idempotency::{self, Idempotency},
    reviews::model::{
        AddReply, CommentAnchor, CreateComment, DeleteComment, EditComment, PutViewed,
        SetCompleted, SubmitReview,
    },
    reviews::mutation::NewComment,
};
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::Response,
    Json,
};

pub(super) async fn read(
    State(api): State<ReviewApi>,
    route: ReviewRoute,
    headers: HeaderMap,
) -> Result<Response> {
    crate::reviews::api::browser_gate(&api, &headers, &route, false).await?;
    let review = api.store.read(&route.target).await?.ok_or_else(|| {
        Error::new(
            StatusCode::NOT_FOUND,
            "review_missing",
            "review not opened; open comparison first",
        )
    })?;
    bounded_json(&review)
}
pub(super) async fn create(
    State(api): State<ReviewApi>,
    route: ReviewRoute,
    headers: HeaderMap,
    Json(request): Json<CreateComment>,
) -> Result<Response> {
    request.locator.snapshot.validate_locator()?;
    if request.locator.snapshot.review_target() != route.target {
        return Err(Error::invalid("anchor target differs from review"));
    }
    super::super::validation::body_text(&request.body)?;
    let key = idempotency::header(&headers)?;
    let grant = crate::reviews::api::browser_gate(&api, &headers, &route, true).await?;
    let idempotency = key
        .map(|key| {
            Idempotency::create(
                &(&grant.actor).into(),
                key,
                &(&request.body, &request.locator, &request.lines),
            )
        })
        .transpose()?;
    let current = api
        .store
        .require(&route.target, &request.generation)
        .await?;
    if let Some(idempotency) = &idempotency {
        // A committed create needs no pinned file: answer before service.file(), so the retry
        // still succeeds when that fetch would fail. browser_gate above has already run.
        if idempotency.seen(&current.review)? {
            return bounded_json(&current);
        }
    }
    let anchor = comment_anchor(&api, &request, grant.repository.id).await?;
    let new = NewComment {
        generation: &request.generation,
        body: &request.body,
        anchor,
        idempotency: idempotency.as_ref(),
    };
    bounded_json(
        &api.store
            .create_comment(&route.target, &grant.actor, new)
            .await?,
    )
}
/// Resolves the request's locator to a stored anchor with the quoted lines.
async fn comment_anchor(
    api: &ReviewApi,
    request: &CreateComment,
    repository_id: u64,
) -> Result<CommentAnchor> {
    // file() verifies the complete pinned locator on this replica, even for file-only placeholders.
    let file = api
        .service
        .file(request.locator.clone(), repository_id)
        .await?;
    let quote = match &request.lines {
        Some(lines) => Some(crate::diff::quote(
            &file,
            lines.side,
            lines.start,
            lines.end,
        )?),
        None => None,
    };
    Ok(CommentAnchor {
        url: api.snapshot_url(&request.locator.snapshot)?,
        snapshot: request.locator.snapshot.clone(),
        file: file.file,
        quote,
    })
}
pub(super) async fn edit(
    State(api): State<ReviewApi>,
    route: ReviewRoute,
    headers: HeaderMap,
    Json(request): Json<EditComment>,
) -> Result<Response> {
    let grant = crate::reviews::api::browser_gate(&api, &headers, &route, true).await?;
    bounded_json(
        &api.store
            .edit_comment(&route.target, &grant.actor, route.comment()?, &request)
            .await?,
    )
}
pub(super) async fn delete(
    State(api): State<ReviewApi>,
    route: ReviewRoute,
    headers: HeaderMap,
    Json(request): Json<DeleteComment>,
) -> Result<Response> {
    let grant = crate::reviews::api::browser_gate(&api, &headers, &route, true).await?;
    bounded_json(
        &api.store
            .delete_comment(&route.target, &grant.actor, route.comment()?, &request)
            .await?,
    )
}
pub(super) async fn submit(
    State(api): State<ReviewApi>,
    route: ReviewRoute,
    headers: HeaderMap,
    Json(request): Json<SubmitReview>,
) -> Result<Response> {
    let grant = crate::reviews::api::browser_gate(&api, &headers, &route, true).await?;
    bounded_json(
        &api.store
            .submit(&route.target, &grant.actor, &request)
            .await?,
    )
}
pub(super) async fn reply(
    State(api): State<ReviewApi>,
    route: ReviewRoute,
    headers: HeaderMap,
    Json(request): Json<AddReply>,
) -> Result<Response> {
    let key = idempotency::header(&headers)?;
    let grant = crate::reviews::api::browser_gate(&api, &headers, &route, true).await?;
    let actor = (&grant.actor).into();
    let comment = route.comment()?;
    let idempotency = key
        .map(|key| Idempotency::reply(&actor, comment, key, &request.body))
        .transpose()?;
    bounded_json(
        &api.store
            .reply(
                &route.target,
                &actor,
                comment,
                &request,
                idempotency.as_ref(),
            )
            .await?,
    )
}
pub(super) async fn complete(
    State(api): State<ReviewApi>,
    route: ReviewRoute,
    headers: HeaderMap,
    Json(request): Json<SetCompleted>,
) -> Result<Response> {
    crate::reviews::api::browser_gate(&api, &headers, &route, true).await?;
    bounded_json(
        &api.store
            .complete(&route.target, route.comment()?, &request)
            .await?,
    )
}
pub(super) async fn viewed(
    State(api): State<ReviewApi>,
    route: ReviewRoute,
    headers: HeaderMap,
) -> Result<Response> {
    let grant = crate::reviews::api::browser_gate(&api, &headers, &route, false).await?;
    bounded_json(
        &api.store
            .read_viewed(
                &route.target,
                route.generation()?,
                grant.actor.github_user_id,
            )
            .await?,
    )
}
pub(super) async fn put_viewed(
    State(api): State<ReviewApi>,
    route: ReviewRoute,
    headers: HeaderMap,
    Json(request): Json<PutViewed>,
) -> Result<Response> {
    let grant = crate::reviews::api::browser_gate(&api, &headers, &route, true).await?;
    bounded_json(
        &api.store
            .put_viewed(&route.target, grant.actor.github_user_id, &request)
            .await?,
    )
}
