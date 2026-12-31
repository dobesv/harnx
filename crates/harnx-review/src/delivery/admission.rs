// SPDX-License-Identifier: MIT OR Apache-2.0

//! The admission ids of submissions, by which a session tells a prompt it already has.

use super::digest_id;
use crate::model::ReviewTarget;

/// What identifies the target of a delivered review in the admission ids of its submissions. Ids
/// in session logs were made from this, so it can't change without prompting sessions again.
pub(super) fn target_fields(target: &ReviewTarget) -> Option<Vec<String>> {
    match target {
        ReviewTarget::Commit { repo_id, head_sha } => Some(vec![
            "commit".to_owned(),
            repo_id.to_string(),
            head_sha.to_ascii_lowercase(),
        ]),
        ReviewTarget::Plan { plan_url } => Some(vec!["plan".to_owned(), plan_url.clone()]),
        _ => None,
    }
}

/// [`admission_id`](super::admission_id) for a submission to the review with these
/// [`target_fields`]. The leading part can't be a repository id or `plan`, so it's never the id of
/// another kind of delivery.
pub(super) fn submission_admission_id(
    target: &[String],
    generation: &str,
    number: u64,
    storage_key: &str,
) -> String {
    let number = number.to_string();
    let mut parts = vec!["submission"];
    parts.extend(target.iter().map(String::as_str));
    parts.extend([generation, &number, storage_key]);
    digest_id(&parts)
}
