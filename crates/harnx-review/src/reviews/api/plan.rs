// SPDX-License-Identifier: MIT OR Apache-2.0

//! Browser routes for plan reviews, in both modes: the page shell at `/plans/{plan}` and the
//! plan API under `/api/plans/{plan}`.
//!
//! A plan is served only when it has a review document (created by linking the plan) and the
//! request carries that document's token ([`access`]). Attachments are not served here: they
//! come from the separate attachment listener ([`attachment`]), and only when the plan's items
//! link them. There is no generic `cid:` read. Plan reviews have no viewed state and no event
//! stream: the page reloads after each mutation.
//!
//! `{plan}` in every path is the canonical plan index URL encoded once with
//! `encodeURIComponent`, so the `%2F` in the agent segment arrives as `%252F` and decodes back
//! to `%2F`.

pub mod access;
pub mod attachment;
mod create;
mod view;

pub use access::{AttachmentOrigin, PlanAccess};
pub use create::CreatePlanComment;
pub use view::PreviewKind;

use super::super::{
    idempotency::{self, Idempotency},
    model::{AddReply, DeleteComment, EditComment, ReviewVersion, SetCompleted, SubmitReview},
    ReviewStore,
};
use crate::{
    auth::VerifiedBrowser,
    error::{Error, Result},
    model::ReviewTarget,
    plan_source::{PlanSource, PlanUrl},
    reviews::model::PlanToken,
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

/// `value` encoded like JavaScript's `encodeURIComponent`.
fn encode_component(value: &str) -> String {
    utf8_percent_encode(value, URI_COMPONENT).to_string()
}

/// The browser page of a plan review without its token:
/// `<base>plans/<encodeURIComponent(plan_url)>`. Stored as the review URL and shown in
/// feedback; it opens nothing on its own.
pub fn plan_page_url(base: &url::Url, plan: &PlanUrl) -> String {
    format!("{base}plans/{}", encode_component(&plan.to_string()))
}

/// The link `reviews_link_plan` returns: [`plan_page_url`] with the review's token.
pub fn plan_link_url(base: &url::Url, plan: &PlanUrl, token: &PlanToken) -> String {
    format!(
        "{}?token={}",
        plan_page_url(base, plan),
        encode_component(token.expose())
    )
}

/// State of the plan review routes.
#[derive(Clone)]
pub struct PlanReviewState {
    pub service: Arc<Service>,
    pub store: Arc<ReviewStore>,
    pub plans: Arc<dyn PlanSource>,
    pub access: Arc<PlanAccess>,
}

impl PlanReviewState {
    /// The plan page shell and the plan API, mounted under the public base prefix. They are
    /// mounted together so neither can be enabled without the other.
    pub fn router(self) -> Router {
        let prefix = self.service.cache.config().prefix().to_owned();
        let routes = Router::new()
            .route("/plans/{plan}", get(page))
            .route("/api/plans/{plan}", get(view::read))
            .route("/api/plans/{plan}/feedback", get(feedback))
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

async fn page(State(api): State<PlanReviewState>, Path(plan): Path<String>) -> Result<Response> {
    crate::http::plan_page(
        &api.service,
        &plan,
        api.access.attachment_source().as_deref(),
    )
    .await
}

/// The plan URL, its review target and the stored review, when the request may read it: the
/// review document exists and the request carries its token. Anything else is the same 404.
async fn linked(
    api: &PlanReviewState,
    plan: &str,
    headers: &HeaderMap,
) -> Result<(PlanUrl, ReviewTarget, ReviewVersion)> {
    let plan = PlanUrl::parse(plan)?;
    let target = ReviewTarget::Plan {
        plan_url: plan.to_string(),
    };
    let review = api.store.read(&target).await?.ok_or(access::NOT_FOUND)?;
    access::read(&review.review, access::token(headers))?;
    Ok((plan, target, review))
}

/// [`linked`] for a mutation of `generation`: the token must belong to that generation, so a
/// page opened from an older link can't write to a newer review. Checked before the store's
/// own generation fence, which still answers 410 when the review changes underneath.
async fn linked_write(
    api: &PlanReviewState,
    plan: &str,
    headers: &HeaderMap,
    generation: &str,
) -> Result<(PlanUrl, ReviewTarget)> {
    let (plan, target, review) = linked(api, plan, headers).await?;
    access::write(&review.review, access::token(headers), generation)?;
    Ok((plan, target))
}

/// Submitted-only reader. Takes the verified browser like every plan route, so the handler
/// refuses to run if it is ever mounted without [`crate::access::AccessMode::protect`].
async fn feedback(
    _browser: VerifiedBrowser,
    State(api): State<PlanReviewState>,
    Path(plan): Path<String>,
    headers: HeaderMap,
    Query(query): Query<crate::reviews::feedback::FeedbackQuery>,
) -> Result<Response> {
    let (_, target, stored) = linked(&api, &plan, &headers).await?;
    let result = crate::reviews::feedback::read_feedback(&target, &stored, &query)?;
    crate::http::bounded_json(&result)
}

/// [`linked_write`] for a route naming one comment: a malformed comment id is a 400, like the
/// commit review routes, before the review is read.
async fn linked_comment(
    api: &PlanReviewState,
    plan: &str,
    comment: &str,
    headers: &HeaderMap,
    generation: &str,
) -> Result<ReviewTarget> {
    crate::reviews::validation::generation_id(comment)?;
    linked_write(api, plan, headers, generation)
        .await
        .map(|(_, target)| target)
}
const ITEM_CHANGED: Error = Error::new(
    StatusCode::CONFLICT,
    "plan_item_changed",
    "plan item changed; retain editor text, reload and comment again",
);

async fn edit(
    State(api): State<PlanReviewState>,
    Path((plan, comment)): Path<(String, String)>,
    browser: VerifiedBrowser,
    headers: HeaderMap,
    Json(request): Json<EditComment>,
) -> Result<Response> {
    let actor = browser.actor();
    let target = linked_comment(&api, &plan, &comment, &headers, &request.generation).await?;
    api.respond(
        api.store
            .edit_comment(&target, actor, &comment, &request)
            .await?,
    )
}

async fn delete(
    State(api): State<PlanReviewState>,
    Path((plan, comment)): Path<(String, String)>,
    browser: VerifiedBrowser,
    headers: HeaderMap,
    Json(request): Json<DeleteComment>,
) -> Result<Response> {
    let actor = browser.actor();
    let target = linked_comment(&api, &plan, &comment, &headers, &request.generation).await?;
    api.respond(
        api.store
            .delete_comment(&target, actor, &comment, &request)
            .await?,
    )
}

async fn reply(
    State(api): State<PlanReviewState>,
    Path((plan, comment)): Path<(String, String)>,
    browser: VerifiedBrowser,
    headers: HeaderMap,
    Json(request): Json<AddReply>,
) -> Result<Response> {
    let key = idempotency::header(&headers)?;
    let actor = browser.actor().into();
    let target = linked_comment(&api, &plan, &comment, &headers, &request.generation).await?;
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
    browser: VerifiedBrowser,
    headers: HeaderMap,
    Json(request): Json<SetCompleted>,
) -> Result<Response> {
    let actor = browser.actor();
    let target = linked_comment(&api, &plan, &comment, &headers, &request.generation).await?;
    api.respond(
        api.store
            .complete(&target, actor, &comment, &request)
            .await?,
    )
}

async fn submit(
    State(api): State<PlanReviewState>,
    Path(plan): Path<String>,
    browser: VerifiedBrowser,
    headers: HeaderMap,
    Json(request): Json<SubmitReview>,
) -> Result<Response> {
    let actor = browser.actor();
    let (_, target) = linked_write(&api, &plan, &headers, &request.generation).await?;
    api.respond(api.store.submit(&target, actor, &request).await?)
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
        assert_eq!(
            plan_link_url(&base, &plan, &PlanToken::new("a-b_c".into())),
            "http://127.0.0.1:4000/plans/cid%3Aplan%3Apantheon%252Fdaedalus%2FayLHiQ%2Fplan-review-tooling?token=a-b_c"
        );
    }
}
