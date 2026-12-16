// SPDX-License-Identifier: MIT OR Apache-2.0

//! Snapshot fingerprint: changes with any activity the poll schedule cares about.

use crate::watch::github::Snapshot;
use harnx_core::crypto::sha256;
use serde::Serialize;

#[derive(Serialize)]
struct Shape<'a> {
    updated_at: &'a str,
    state: &'a str,
    merged: bool,
    head: &'a str,
    mergeable: Option<bool>,
    comments: Option<Vec<(u64, &'a str)>>,
    review_comments: Option<Vec<(u64, &'a str)>>,
    /// Reviews have no `updated_at`: id, state and a hash of the body.
    reviews: Option<Vec<(u64, &'a str, String)>>,
    check_runs: Option<Vec<(u64, &'a str, Option<&'a str>)>>,
    statuses: Option<Vec<(u64, &'a str)>>,
}

/// Hex SHA-256 over the snapshot's activity-relevant fields. `mergeable` is the last
/// definite value, so `null` never counts as a change.
pub(super) fn of(snapshot: &Snapshot, mergeable: Option<bool>) -> String {
    let pull = &snapshot.pull;
    let shape = Shape {
        updated_at: &pull.updated_at,
        state: &pull.state,
        merged: pull.is_merged(),
        head: &pull.head.sha,
        mergeable,
        comments: snapshot
            .issue_comments
            .as_ref()
            .map(|list| list.iter().map(|c| (c.id, c.updated_at.as_str())).collect()),
        review_comments: snapshot
            .review_comments
            .as_ref()
            .map(|list| list.iter().map(|c| (c.id, c.updated_at.as_str())).collect()),
        reviews: snapshot.reviews.as_ref().map(|list| {
            list.iter()
                .map(|r| {
                    let body = sha256(r.body.as_deref().unwrap_or_default());
                    (r.id, r.state.as_str(), body)
                })
                .collect()
        }),
        check_runs: snapshot.check_runs.as_ref().map(|list| {
            list.iter()
                .map(|c| (c.id, c.status.as_str(), c.conclusion.as_deref()))
                .collect()
        }),
        statuses: snapshot
            .statuses
            .as_ref()
            .map(|list| list.iter().map(|s| (s.id, s.state.as_str())).collect()),
    };
    sha256(&serde_json::to_string(&shape).unwrap_or_default())
}
