// SPDX-License-Identifier: MIT OR Apache-2.0

//! Creating a plan comment: the anchor is checked against the plan as stored now, and a line
//! comment quotes the lines it covers.

use super::{linked_write, plan_page_url, PlanReviewState, ITEM_CHANGED};
use crate::{
    auth::VerifiedBrowser,
    error::{Error, Result},
    plan_source::{plan_quote, ItemContent, PlanSource, PlanSourceError, PlanUrl},
    reviews::{
        idempotency::{self, Idempotency},
        model::{AnchorLocation, CommentAnchor, PlanAnchor, PlanLines, PlanQuote},
        mutation::NewComment,
        validation,
    },
};
use axum::{
    extract::{Path, State},
    http::HeaderMap,
    response::Response,
    Json,
};
use harnx_core::cid_url::CidUrl;
use serde::{Deserialize, Serialize};

/// `POST /api/plans/{plan}/comments`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreatePlanComment {
    pub generation: String,
    pub body: String,
    /// A `cid:plan:` index/task/note URL of this plan, or a `cid:media:` attachment it links.
    pub item_url: String,
    /// Required for plan items: the revision the reviewer saw. Must be absent for attachments.
    #[serde(default)]
    pub revision: Option<u64>,
    /// 1-based inclusive line range over the item's stored content; absent for whole-item and
    /// attachment comments.
    #[serde(default)]
    pub lines: Option<PlanLines>,
}

pub(super) async fn create(
    State(api): State<PlanReviewState>,
    Path(plan): Path<String>,
    browser: VerifiedBrowser,
    headers: HeaderMap,
    Json(request): Json<CreatePlanComment>,
) -> Result<Response> {
    validation::body_text(&request.body)?;
    let key = idempotency::header(&headers)?;
    let actor = browser.actor();
    let (plan, target) = linked_write(&api, &plan, &headers, &request.generation).await?;
    let idempotency = key
        .map(|key| {
            Idempotency::create(
                &actor.into(),
                key,
                &(
                    &request.body,
                    &request.item_url,
                    &request.revision,
                    &request.lines,
                ),
            )
        })
        .transpose()?;
    let current = api.store.require(&target, &request.generation).await?;
    if let Some(idempotency) = &idempotency {
        // A committed create answers without re-reading the plan, so a retry succeeds even
        // after the item changed.
        if idempotency.seen(&current.review)? {
            return idempotency
                .replay(current)
                .comment_response(api.public_base());
        }
    }
    let new = NewComment {
        generation: &request.generation,
        body: &request.body,
        anchor: comment_anchor(&api, &plan, &request).await?,
        idempotency: idempotency.as_ref(),
    };
    let written = api.store.create_comment(&target, actor, new).await?;
    written.comment_response(api.public_base())
}

/// The request's anchor, checked against the plan as stored now, with the anchored lines quoted.
async fn comment_anchor(
    api: &PlanReviewState,
    plan: &PlanUrl,
    request: &CreatePlanComment,
) -> Result<CommentAnchor> {
    let anchor = PlanAnchor {
        item_url: request.item_url.clone(),
        revision: request.revision,
        lines: request.lines,
        quote: None,
    };
    let url = validation::plan_anchor(plan, &anchor)?;
    let quote = anchored_quote(api.plans.as_ref(), plan, &url, &anchor).await?;
    Ok(CommentAnchor {
        url: plan_page_url(&api.service.cache.config().public_base, plan),
        location: AnchorLocation::Plan {
            plan: PlanAnchor { quote, ..anchor },
        },
    })
}

async fn anchored_quote(
    plans: &dyn PlanSource,
    plan: &PlanUrl,
    url: &CidUrl,
    anchor: &PlanAnchor,
) -> Result<Option<PlanQuote>> {
    match url {
        CidUrl::Plan { .. } => {
            let index = plan_index(plans, plan).await?;
            let item = if url == plan.as_cid() {
                index
            } else {
                plans.item(url).await.map_err(|error| match error {
                    PlanSourceError::NotFound(_) => ITEM_CHANGED,
                    other => other.into(),
                })?
            };
            item_quote(&item, anchor)
        }
        CidUrl::Media { .. } => linked_attachment(plans, plan, url).await.map(|()| None),
    }
}

/// A task or note can outlive its plan's index when a plan deletion stops partway; the plan
/// view needs the index, so a comment saved then could never be shown. `plan_not_found` then,
/// for a comment on the index itself too, rather than `plan_item_changed`.
async fn plan_index(plans: &dyn PlanSource, plan: &PlanUrl) -> Result<ItemContent> {
    Ok(plans.item(plan.as_cid()).await?)
}

/// The quoted lines of a plan item still at the revision the reviewer saw.
fn item_quote(item: &ItemContent, anchor: &PlanAnchor) -> Result<Option<PlanQuote>> {
    if Some(item.revision) != anchor.revision {
        return Err(ITEM_CHANGED);
    }
    anchor
        .lines
        .map(|lines| plan_quote(&item.content, lines.start, lines.end))
        .transpose()
}

/// Attachment comments quote nothing; the plan must link the attachment.
async fn linked_attachment(plans: &dyn PlanSource, plan: &PlanUrl, url: &CidUrl) -> Result<()> {
    plans
        .linked_attachment(plan, url)
        .await?
        .map(|_| ())
        .ok_or(Error::invalid("attachment is not linked from this plan"))
}
