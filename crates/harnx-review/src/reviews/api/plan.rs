// SPDX-License-Identifier: MIT OR Apache-2.0

//! Browser routes for plan reviews. Local mode only: [`crate::local::LocalRuntime::router`]
//! mounts them and hosted routers never do.
//!
//! A plan is served only when it has a review document (created by linking the plan), and an
//! attachment only when the plan's items link it. There is no generic `cid:` read. Plan reviews
//! have no viewed state and no event stream: the page reloads after each mutation.
//!
//! `{plan}` in every path is the canonical plan index URL encoded once with
//! `encodeURIComponent`, so the `%2F` in the agent segment arrives as `%252F` and decodes back
//! to `%2F`.

mod create;
mod view;

pub use create::CreatePlanComment;
pub use view::PreviewKind;

use super::super::{
    idempotency::{self, Idempotency},
    model::{AddReply, DeleteComment, EditComment, ReviewVersion, SetCompleted, SubmitReview},
    ReviewStore,
};
use crate::{
    auth::BrowserActor,
    error::{Error, Result},
    local::LocalAccess,
    model::ReviewTarget,
    plan_source::{PlanSource, PlanUrl},
    Service,
};
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{get, patch, post, put},
    Json, Router,
};
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use std::sync::Arc;

/// Largest attachment the preview route serves. Plan attachments are mostly small mockups and
/// screenshots; this matches the server's JSON response bound
/// ([`crate::policy::HTTP_RESPONSE_BYTES`]). Larger attachments stay listed with a reason.
pub const PLAN_ATTACHMENT_BYTES: u64 = crate::policy::HTTP_RESPONSE_BYTES as u64;

/// `encodeURIComponent`'s unreserved set: everything else is percent-encoded.
const URI_COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

/// Marker a handler puts in its response extensions to have the local security middleware send
/// `X-Frame-Options: SAMEORIGIN` instead of `DENY`. Only image attachment previews set it.
#[derive(Clone, Copy, Debug)]
pub struct SameOriginFraming;

/// The browser page of a plan review: `<base>plans/<encodeURIComponent(plan_url)>`.
pub fn plan_page_url(base: &url::Url, plan: &PlanUrl) -> String {
    let encoded = utf8_percent_encode(&plan.to_string(), URI_COMPONENT).to_string();
    format!("{base}plans/{encoded}")
}

/// State of the plan review routes.
#[derive(Clone)]
pub struct PlanReviewState {
    pub service: Arc<Service>,
    pub store: Arc<ReviewStore>,
    pub access: Arc<LocalAccess>,
    pub plans: Arc<dyn PlanSource>,
}

impl PlanReviewState {
    /// Plan review routes, mounted under the public base prefix.
    pub fn router(self) -> Router {
        let prefix = self.service.cache.config().prefix().to_owned();
        let routes = Router::new()
            .route("/api/plans/{plan}", get(view::read))
            .route("/api/plans/{plan}/feedback", get(feedback))
            .route("/api/plans/{plan}/attachment", get(view::attachment))
            .route("/api/plans/{plan}/comments", post(create::create))
            .route(
                "/api/plans/{plan}/comments/{comment_id}",
                patch(edit).delete(delete),
            )
            .route(
                "/api/plans/{plan}/comments/{comment_id}/replies",
                post(reply),
            )
            .route(
                "/api/plans/{plan}/comments/{comment_id}/completed",
                put(complete),
            )
            .route("/api/plans/{plan}/submit", post(submit));
        super::mount(&prefix, routes).with_state(self)
    }
    fn respond(&self, review: ReviewVersion) -> Result<Response> {
        crate::http::bounded_json(&review.rebased(&self.service.cache.config().public_base))
    }

    /// [`Self::respond`] plus the id of the comment a create added or replayed.
    fn respond_created(
        &self,
        review: ReviewVersion,
        comment_id: Option<String>,
    ) -> Result<Response> {
        #[derive(serde::Serialize)]
        struct Created {
            #[serde(flatten)]
            version: ReviewVersion,
            comment_id: Option<String>,
        }
        crate::http::bounded_json(&Created {
            version: review.rebased(&self.service.cache.config().public_base),
            comment_id,
        })
    }
}

/// The plan URL and its review target. The review document must exist: unlinked plans are not
/// served.
async fn linked(store: &ReviewStore, plan: &str) -> Result<(PlanUrl, ReviewTarget, ReviewVersion)> {
    let plan = PlanUrl::parse(plan)?;
    let target = ReviewTarget::Plan {
        plan_url: plan.to_string(),
    };
    let review = store.read(&target).await?.ok_or(NOT_LINKED)?;
    Ok((plan, target, review))
}

/// Submitted-only local reader. Uses the same host/origin gate as the plan read routes;
/// hosted routers never mount it.
async fn feedback(
    State(api): State<PlanReviewState>,
    Path(plan): Path<String>,
    Query(query): Query<crate::reviews::feedback::FeedbackQuery>,
) -> Result<Response> {
    api.access.actor()?;
    let (_, target, stored) = linked(&api.store, &plan).await?;
    let result = crate::reviews::feedback::read_feedback(
        &target,
        Some(&stored),
        serde_json::Value::Null,
        &query,
    )?;
    crate::reviews::projection::machine_json(&result, "")
}

/// [`linked`] for a route naming one comment: a malformed comment id is a 400, like the
/// commit review routes, before the review is read.
async fn linked_comment(store: &ReviewStore, plan: &str, comment: &str) -> Result<ReviewTarget> {
    crate::reviews::validation::generation_id(comment)?;
    linked(store, plan).await.map(|(_, target, _)| target)
}

/// Writes need the local origin/CSRF checks and the token owner's identity.
fn writer(access: &LocalAccess, headers: &HeaderMap) -> Result<BrowserActor> {
    access.guard.check_write(headers)?;
    access.actor()
}

const NOT_LINKED: Error = Error::new(
    StatusCode::NOT_FOUND,
    "plan_review_missing",
    "no review for this plan; link the plan first",
);
const ITEM_CHANGED: Error = Error::new(
    StatusCode::CONFLICT,
    "plan_item_changed",
    "plan item changed; retain editor text, reload and comment again",
);

async fn edit(
    State(api): State<PlanReviewState>,
    Path((plan, comment)): Path<(String, String)>,
    headers: HeaderMap,
    Json(request): Json<EditComment>,
) -> Result<Response> {
    let actor = writer(&api.access, &headers)?;
    let target = linked_comment(&api.store, &plan, &comment).await?;
    api.respond(
        api.store
            .edit_comment(&target, &actor, &comment, &request)
            .await?,
    )
}

async fn delete(
    State(api): State<PlanReviewState>,
    Path((plan, comment)): Path<(String, String)>,
    headers: HeaderMap,
    Json(request): Json<DeleteComment>,
) -> Result<Response> {
    let actor = writer(&api.access, &headers)?;
    let target = linked_comment(&api.store, &plan, &comment).await?;
    api.respond(
        api.store
            .delete_comment(&target, &actor, &comment, &request)
            .await?,
    )
}

async fn reply(
    State(api): State<PlanReviewState>,
    Path((plan, comment)): Path<(String, String)>,
    headers: HeaderMap,
    Json(request): Json<AddReply>,
) -> Result<Response> {
    let key = idempotency::header(&headers)?;
    let actor = (&writer(&api.access, &headers)?).into();
    let target = linked_comment(&api.store, &plan, &comment).await?;
    let idempotency = key
        .map(|key| Idempotency::reply(&actor, &comment, key, &request.body))
        .transpose()?;
    api.respond(
        api.store
            .reply(&target, &actor, &comment, &request, idempotency.as_ref())
            .await?,
    )
}

async fn complete(
    State(api): State<PlanReviewState>,
    Path((plan, comment)): Path<(String, String)>,
    headers: HeaderMap,
    Json(request): Json<SetCompleted>,
) -> Result<Response> {
    writer(&api.access, &headers)?;
    let target = linked_comment(&api.store, &plan, &comment).await?;
    api.respond(api.store.complete(&target, &comment, &request).await?)
}

async fn submit(
    State(api): State<PlanReviewState>,
    Path(plan): Path<String>,
    headers: HeaderMap,
    Json(request): Json<SubmitReview>,
) -> Result<Response> {
    let actor = writer(&api.access, &headers)?;
    let (_, target, _) = linked(&api.store, &plan).await?;
    api.respond(api.store.submit(&target, &actor, &request).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_urls_encode_the_plan_url_once() {
        let plan =
            PlanUrl::parse("cid:plan:pantheon%2Fdaedalus/ayLHiQ/plan-review-tooling").unwrap();
        let base: url::Url = "http://127.0.0.1:4000/".parse().unwrap();
        assert_eq!(
            plan_page_url(&base, &plan),
            "http://127.0.0.1:4000/plans/cid%3Aplan%3Apantheon%252Fdaedalus%2FayLHiQ%2Fplan-review-tooling"
        );
    }
}
