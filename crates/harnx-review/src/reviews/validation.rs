// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{
    digest,
    model::{PlanAnchor, ViewedFile},
};
use crate::{
    error::{Error, Result},
    model::{is_oid, validate_path, ReviewTarget},
    plan_source::PlanUrl,
};
use harnx_core::cid_url::CidUrl;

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
        ReviewTarget::Plan { .. } => {
            return Err(Error::invalid(
                "plan reviews have no repository id or head SHA",
            ))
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
/// Targets that machine callers (the `reviews` tools) may answer: pushed commits and plans.
pub(super) fn machine_target(target: &ReviewTarget) -> Result<()> {
    match target {
        ReviewTarget::Plan { plan_url } => plan_target_url(plan_url).map(|_| ()),
        _ => pushed_parts(target).map(|_| ()),
    }
}

/// Key prefix of plan review documents (`p.<sha256(target)>`). Git reviews use `r.`, so the two
/// namespaces never share a key prefix.
pub(super) const PLAN_KEY_PREFIX: &str = "p.";

pub(super) fn target_key(target: &ReviewTarget) -> Result<String> {
    if let ReviewTarget::Plan { plan_url } = target {
        plan_target_url(plan_url)?;
        return Ok(format!("{PLAN_KEY_PREFIX}{}", digest(target)?));
    }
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
/// The canonical plan index URL of a plan review target.
pub(super) fn plan_target_url(plan_url: &str) -> Result<PlanUrl> {
    PlanUrl::parse(plan_url).map_err(|_| Error::invalid("invalid plan review target"))
}

/// Checks a plan anchor's shape against the plan it is stored on: a plan item URL of this plan
/// with the revision it was made against, or an attachment URL without revision or lines. A
/// quote, when present, covers exactly the anchored lines. Whether an attachment is referenced
/// from the plan and whether the revision is current are checked against the plan's content by
/// the caller. Returns the anchored item's parsed URL.
pub(super) fn plan_anchor(plan: &PlanUrl, anchor: &PlanAnchor) -> Result<CidUrl> {
    let url = crate::plan_source::parse_canonical(&anchor.item_url)
        .ok_or_else(|| Error::invalid("invalid plan item URL"))?;
    let owned = plan.owns_item(&url);
    anchored_item(&url, owned, anchor)
        .and_then(|()| anchored_lines(anchor))
        .map(|()| url)
        .map_err(Error::invalid)
}

/// What a plan anchor may carry for the kind of item it names.
fn anchored_item(
    url: &CidUrl,
    owned: bool,
    anchor: &PlanAnchor,
) -> std::result::Result<(), &'static str> {
    match url {
        CidUrl::Plan { .. } if !owned => Err("anchor belongs to another plan"),
        CidUrl::Plan { .. } if anchor.revision.is_none() => {
            Err("plan item anchors need the item revision")
        }
        CidUrl::Plan { .. } => Ok(()),
        CidUrl::Media { .. }
            if anchor.revision.is_some() || anchor.lines.is_some() || anchor.quote.is_some() =>
        {
            Err("attachment comments cover the whole attachment: no revision or lines")
        }
        CidUrl::Media { .. } => Ok(()),
    }
}

/// A plan anchor's line range, and its quote covering exactly those lines.
fn anchored_lines(anchor: &PlanAnchor) -> std::result::Result<(), &'static str> {
    match (&anchor.lines, &anchor.quote) {
        (None, None) => Ok(()),
        (Some(lines), quote) if lines.start >= 1 && lines.end >= lines.start => match quote {
            Some(quote) if quote.start != lines.start || quote.end != lines.end => {
                Err("plan quote does not match the anchored lines")
            }
            _ => Ok(()),
        },
        (Some(_), _) => Err("invalid line range"),
        (None, Some(_)) => Err("plan quote without lines"),
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reviews::{
        model::{PlanLines, PlanQuote},
        registrations::Registrations,
        ReviewStore,
    };

    const PLAN: &str = "cid:plan:pantheon%2Fdaedalus/ayLHiQ/plan-review-tooling";
    const HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn plan_target() -> ReviewTarget {
        ReviewTarget::Plan {
            plan_url: PLAN.into(),
        }
    }

    fn sha256_hex(text: &str) -> String {
        use sha2::{Digest, Sha256};
        Sha256::digest(text.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    #[test]
    fn git_target_keys_are_unchanged() {
        let head = "a".repeat(40);
        let commit = ReviewTarget::Commit {
            repo_id: 42,
            head_sha: head.clone(),
        };
        let expected = sha256_hex(&format!(
            r#"{{"head_sha":"{head}","kind":"commit","repo_id":42}}"#
        ));
        assert_eq!(
            target_key(&commit).unwrap(),
            format!("r.42.pushed.{expected}")
        );
        let local = ReviewTarget::LocalCommit {
            repo_id: 42,
            head_sha: head,
        };
        assert!(target_key(&local).unwrap().starts_with("r.42."));
        assert_eq!(
            Registrations::target_prefix(&commit).unwrap(),
            format!("r.42.pushed.{}.s.", "a".repeat(40))
        );
    }

    #[test]
    fn plan_keys_use_their_own_namespace() {
        let target = plan_target();
        let expected = sha256_hex(&format!(r#"{{"kind":"plan","plan_url":"{PLAN}"}}"#));
        let key = target_key(&target).unwrap();
        assert_eq!(key, format!("p.{expected}"));
        assert!(!key.starts_with("r."));

        let registrations = Registrations::target_prefix(&target).unwrap();
        assert_eq!(registrations, format!("p.{expected}.s."));
        assert!(!registrations.starts_with("r."));

        let viewed = ReviewStore::viewed_key(&target, &"0".repeat(32), 7).unwrap();
        assert!(viewed.starts_with(&format!("v.p.{expected}.")));

        // Item URLs and non-canonical spellings aren't review targets.
        for plan_url in [
            format!("{PLAN}/tasks/t1"),
            "cid:plan:pantheon/daedalus/ayLHiQ/plan-review-tooling".into(),
        ] {
            assert!(target_key(&ReviewTarget::Plan { plan_url }).is_err());
        }
        assert!(target_parts(&target).is_err());
        assert!(pushed_parts(&target).is_err());
    }

    fn anchor(item_url: String, revision: Option<u64>) -> PlanAnchor {
        PlanAnchor {
            item_url,
            revision,
            lines: None,
            quote: None,
        }
    }

    #[test]
    fn plan_anchors_are_checked_against_their_plan() {
        let plan = plan_target_url(PLAN).unwrap();
        let task = format!("{PLAN}/tasks/t1");
        let media = format!("cid:media:pantheon%2Fdaedalus/ayLHiQ/{HASH}");

        assert!(plan_anchor(&plan, &anchor(PLAN.into(), Some(3))).is_ok());
        assert!(plan_anchor(&plan, &anchor(task.clone(), Some(3))).is_ok());
        assert!(plan_anchor(&plan, &anchor(media.clone(), None)).is_ok());

        // Plan items need a revision; attachments refuse revision and lines.
        assert!(plan_anchor(&plan, &anchor(task.clone(), None)).is_err());
        assert!(plan_anchor(&plan, &anchor(media.clone(), Some(1))).is_err());
        let mut lined_media = anchor(media, None);
        lined_media.lines = Some(PlanLines { start: 1, end: 1 });
        assert!(plan_anchor(&plan, &lined_media).is_err());

        // Another plan's items and malformed URLs are rejected.
        let other = "cid:plan:pantheon%2Fdaedalus/ayLHiQ/other/tasks/t1".to_string();
        assert!(plan_anchor(&plan, &anchor(other, Some(1))).is_err());
        assert!(plan_anchor(&plan, &anchor("cid:plan:nope".into(), Some(1))).is_err());

        let mut lined = anchor(task, Some(3));
        lined.lines = Some(PlanLines { start: 2, end: 4 });
        lined.quote = Some(PlanQuote {
            start: 2,
            end: 4,
            text: "x\ny\nz\n".into(),
        });
        assert!(plan_anchor(&plan, &lined).is_ok());
        lined.quote.as_mut().unwrap().end = 5;
        assert!(plan_anchor(&plan, &lined).is_err());
        lined.lines = Some(PlanLines { start: 0, end: 1 });
        lined.quote = None;
        assert!(plan_anchor(&plan, &lined).is_err());
        lined.lines = None;
        lined.quote = Some(PlanQuote {
            start: 1,
            end: 1,
            text: "x".into(),
        });
        assert!(plan_anchor(&plan, &lined).is_err());
    }
}
