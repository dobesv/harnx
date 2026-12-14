// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{digest, model::ViewedFile};
use crate::{
    error::{Error, Result},
    model::{is_oid, validate_path, ReviewTarget},
};

pub(super) const COMMENTS: usize = 300;
const MAPPING_BYTES: usize = 512;
const FINGERPRINT_BYTES: usize = 64;
const GENERATION_BYTES: usize = 32;
pub(super) const REPLIES: usize = 100;
pub(super) const REVIEWERS: usize = 300;
pub(super) const BODY_BYTES: usize = 16 * 1024;
pub(super) const VIEWED_FILES: usize = 2000;

pub(super) fn target_parts(target: &ReviewTarget) -> Result<(u64, &str)> {
    let (id, head) = match target {
        ReviewTarget::Commit { repo_id, head_sha }
        | ReviewTarget::LocalCommit { repo_id, head_sha } => (*repo_id, head_sha),
        ReviewTarget::Worktree {
            repo_id,
            head_sha,
            mapping,
            fingerprint,
        } => {
            if mapping.is_empty()
                || mapping.len() > MAPPING_BYTES
                || fingerprint.len() != FINGERPRINT_BYTES
                || !fingerprint.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Err(Error::invalid("invalid worktree review target"));
            }
            (*repo_id, head_sha)
        }
    };
    if id == 0 || !is_oid(head) || head.bytes().any(|b| b.is_ascii_uppercase()) {
        return Err(Error::invalid(
            "review requires immutable repository id and lowercase full head SHA",
        ));
    }
    Ok((id, head))
}
pub(super) fn pushed_parts(target: &ReviewTarget) -> Result<(u64, &str)> {
    if !matches!(target, ReviewTarget::Commit { .. }) {
        return Err(Error::invalid(
            "machine operations support pushed commits only",
        ));
    }
    target_parts(target)
}

pub(super) fn target_key(target: &ReviewTarget) -> Result<String> {
    let (id, _) = target_parts(target)?;
    // Legacy Commit rows could mix local comments (even empty approvals) with pushed ones.
    // A head becoming published later does not establish the provenance of those reviews.
    let prefix = if matches!(target, ReviewTarget::Commit { .. }) {
        "pushed."
    } else {
        ""
    };
    Ok(format!("r.{id}.{prefix}{}", digest(target)?))
}
pub(super) fn body_text(body: &str) -> Result<()> {
    if body.trim().is_empty() {
        return Err(Error::invalid("feedback body must not be empty"));
    }
    if body.len() > BODY_BYTES {
        return Err(Error::limit("feedback body exceeds 16 KiB; shorten text"));
    }
    Ok(())
}
pub(super) fn generation_id(value: &str) -> Result<()> {
    if value.len() != GENERATION_BYTES
        || !value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(Error::invalid("invalid review generation/id"));
    }
    Ok(())
}
pub(super) fn viewed_file(file: &ViewedFile) -> Result<String> {
    validate_path(&file.path)?;
    if !is_oid(&file.base_sha)
        || !is_oid(&file.merge_base_sha)
        || file.old_id.as_ref().is_some_and(|id| !is_content_id(id))
        || file.new_id.as_ref().is_some_and(|id| !is_content_id(id))
    {
        return Err(Error::invalid("invalid viewed content identifiers"));
    }
    // Blob ids are values, not keys: replacing either side must replace/reset this file's state.
    digest(&(&file.base_sha, &file.merge_base_sha, &file.path))
}

fn is_content_id(value: &str) -> bool {
    is_oid(value) || value.strip_prefix("worktree:").is_some_and(is_oid)
}
