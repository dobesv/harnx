// SPDX-License-Identifier: MIT OR Apache-2.0

//! What browsers get of a stored review.

use super::model::{ReviewComment, ReviewDoc, ReviewerReady};
use crate::model::{Repository, ReviewTarget};
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::collections::BTreeMap;

/// The response view of a stored document: everything except the submit count, idempotency
/// records, the plan access token and the ledger. `reviewers` is empty for a review with a ledger.
pub(super) fn public_review<S: serde::Serializer>(
    doc: &ReviewDoc,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct Public<'a> {
        #[serde(skip_serializing_if = "Option::is_none")]
        repository: &'a Option<Repository>,
        target: &'a ReviewTarget,
        generation: &'a str,
        url: &'a str,
        comments: &'a [ReviewComment],
        reviewers: &'a BTreeMap<u64, ReviewerReady>,
        created_at: &'a DateTime<Utc>,
        updated_at: &'a DateTime<Utc>,
    }
    let ReviewDoc {
        repository,
        target,
        generation,
        url,
        comments,
        reviewers,
        created_at,
        updated_at,
        submits: _,
        idempotency: _,
        access_token: _,
        ledger: _,
    } = doc;
    let none_ready = BTreeMap::new();
    let reviewers = reviewers.as_ref().unwrap_or(&none_ready);
    Public {
        repository,
        target,
        generation,
        url,
        comments,
        reviewers,
        created_at,
        updated_at,
    }
    .serialize(serializer)
}
