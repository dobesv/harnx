// SPDX-License-Identifier: MIT OR Apache-2.0

//! Submitting a plan review that has a ledger. An approval is checked against the plan as stored
//! now.

use super::{linked_write, PlanReviewState};
use crate::{
    auth::VerifiedBrowser,
    error::Result,
    reviews::{api::SubmissionBody, idempotency, submission::SubmitCall},
};
use axum::{
    extract::{Path, State},
    http::HeaderMap,
    response::Response,
};

pub(super) async fn submit_unsent(
    State(api): State<PlanReviewState>,
    Path(plan): Path<String>,
    browser: VerifiedBrowser,
    headers: HeaderMap,
    SubmissionBody(request): SubmissionBody,
) -> Result<Response> {
    let key = idempotency::header(&headers)?;
    let (_, target) = linked_write(&api, &plan, &headers, &request.generation).await?;
    let call = SubmitCall {
        key,
        request: &request,
        plans: Some(api.plans.as_ref()),
    };
    let submitted = api
        .store
        .submit_unsent(&target, browser.actor(), call)
        .await?;
    submitted.response(api.public_base())
}
