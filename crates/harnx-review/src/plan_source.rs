// SPDX-License-Identifier: MIT OR Apache-2.0

//! Read-only access to plan content for plan reviews.
//!
//! [`PlanSource`] is the seam plan reviews read through. With the NATS store it
//! is [`NatsPlanSource`], which reads the `harnx_plans` KV bucket and the
//! attachments object store. With the file store it is [`FilePlanSource`], which
//! reads lists of local files. A git-backed source is tracked separately (#3518)
//! and would implement the same trait.
//!
//! Every item has its own revision, so editing one changes only that one's.
//! NATS items are returned as their stored records (YAML front matter plus body)
//! with their KV revisions, and their attachments are the `cid:media:` URLs
//! linked from item bodies. File items are the files' text, with revisions
//! derived from it, and have no attachments.
//!
//! The NATS source never creates buckets: a missing bucket means the plan store
//! is unavailable on this broker.

use async_trait::async_trait;
use harnx_core::cid_url::{CidUrl, PlanItem};
use serde::{Deserialize, Serialize};

use crate::{error::Error, reviews::model::PlanQuote};

mod files;
mod links;
mod nats;
mod version;

pub(crate) use files::MAX_PATHS;
pub use files::{FilePlanSource, FilePlans, PlanRoots};
pub use nats::NatsPlanSource;

/// `url` parsed as a `cid:` URL, only when it is already in canonical spelling, so each item
/// or attachment has exactly one accepted URL.
pub fn parse_canonical(url: &str) -> Option<CidUrl> {
    CidUrl::parse(url)
        .ok()
        .filter(|parsed| parsed.to_string() == url)
}

/// Canonical URL of a plan index, the target of a plan review.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanUrl(CidUrl);

impl PlanUrl {
    /// Parse a canonical `cid:plan:` index URL. Task and note URLs, media
    /// URLs and non-canonical spellings are rejected so one plan has one key.
    pub fn parse(url: &str) -> Result<Self, PlanSourceError> {
        parse_canonical(url)
            .filter(|parsed| {
                matches!(
                    parsed,
                    CidUrl::Plan {
                        item: PlanItem::Index,
                        ..
                    }
                )
            })
            .map(Self)
            .ok_or(PlanSourceError::InvalidUrl)
    }

    pub fn as_cid(&self) -> &CidUrl {
        &self.0
    }

    /// Whether `url` is this plan's index or one of its tasks or notes.
    pub fn owns_item(&self, url: &CidUrl) -> bool {
        match (&self.0, url) {
            (
                CidUrl::Plan { session, slug, .. },
                CidUrl::Plan {
                    session: other_session,
                    slug: other_slug,
                    ..
                },
            ) => session == other_session && slug == other_slug,
            _ => false,
        }
    }
}

// qual:allow(dry, boilerplate) reason: "PlanUrl prints as the CidUrl it wraps; derive_more is not a workspace dependency and a macro for one impl costs more than the impl."
impl std::fmt::Display for PlanUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanItemKind {
    Index,
    Task,
    Note,
}

/// One plan document as stored, with its revision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemContent {
    pub url: String,
    pub kind: PlanItemKind,
    pub title: String,
    /// The stored record (YAML front matter, then the markdown body), or a local file's text.
    pub content: String,
    pub revision: u64,
}

/// A `cid:media:` attachment linked from one or more plan items.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentInfo {
    pub url: String,
    /// `None` when the object is missing from the store or its metadata couldn't be read.
    pub mime_type: Option<String>,
    /// `None` when the object is missing from the store or its metadata couldn't be read.
    pub size: Option<u64>,
    /// Item URLs whose content links this attachment, in item order.
    pub referenced_by: Vec<String>,
    /// The metadata couldn't be read right now (no attachments bucket, a broker error or a
    /// timeout), as opposed to the object being missing. Retrying may succeed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unavailable: bool,
}

/// Which store a plan was loaded from. It decides how [`PlanContent::version`] reads the items.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanOrigin {
    Nats,
    File,
}

/// A plan's index, tasks and notes, plus the attachments they link.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanContent {
    pub plan_url: String,
    pub origin: PlanOrigin,
    /// The index first, then tasks, then notes, each ordered by creation time. A file plan's
    /// notes are in the order they were registered.
    pub items: Vec<ItemContent>,
    pub attachments: Vec<AttachmentInfo>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentBytes {
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, thiserror::Error)]
pub enum PlanSourceError {
    #[error("invalid plan URL")]
    InvalidUrl,
    #[error("invalid plan file paths: {0}")]
    InvalidPaths(&'static str),
    /// A plan file that can't be part of a plan. `path` is as the caller gave it.
    #[error("plan file {path}: {reason}")]
    InvalidFile { path: String, reason: String },
    /// Plan files that each fit but together are more than one page can show. `size` counts the
    /// files read before giving up.
    #[error("the plan's files are too large together: those read so far take {size} bytes as JSON, over the {max} byte limit")]
    FilesTooLarge { size: u64, max: u64 },
    #[error("plan content not found: {0}")]
    NotFound(String),
    #[error("plan store unavailable")]
    Unavailable,
    #[error("plan content is {size} bytes, over the {max} byte limit")]
    TooLarge { size: u64, max: u64 },
    #[error("plan store read failed: {0:#}")]
    Read(anyhow::Error),
}

impl From<PlanSourceError> for Error {
    fn from(error: PlanSourceError) -> Self {
        use axum::http::StatusCode;
        match error {
            PlanSourceError::InvalidUrl => Error::invalid("invalid plan URL"),
            PlanSourceError::InvalidPaths(message) => Error::invalid(message),
            PlanSourceError::InvalidFile { .. } => {
                Error::invalid("a plan file can't be read as plan text")
            }
            PlanSourceError::FilesTooLarge { .. } => {
                Error::invalid("the plan's files are too large together")
            }
            PlanSourceError::NotFound(_) => Error::new(
                StatusCode::NOT_FOUND,
                "plan_not_found",
                "plan content not found",
            ),
            PlanSourceError::Unavailable => Error::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "plan_store_unavailable",
                "plan store unavailable",
            ),
            PlanSourceError::TooLarge { .. } => {
                Error::limit("plan file or attachment exceeds size limit")
            }
            PlanSourceError::Read(error) => {
                eprintln!("harnx-review: plan store read failed: {error:#}");
                Error::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "plan_store_error",
                    "plan store read failed",
                )
            }
        }
    }
}

/// Read-only plan content for plan reviews.
#[async_trait]
pub trait PlanSource: Send + Sync {
    /// The plan's items and linked attachments.
    async fn load(&self, plan: &PlanUrl) -> Result<PlanContent, PlanSourceError>;
    /// [`PlanContent::version`] of the plan as it is now. A source whose attachments take time to
    /// look up should leave them out here: the version doesn't depend on them.
    async fn text_version(&self, plan: &PlanUrl) -> Result<String, PlanSourceError> {
        Ok(self.load(plan).await?.version())
    }
    /// Metadata for `url` when the plan's items link it, `None` when they don't. Cheaper than
    /// [`PlanSource::load`]: no other attachment is looked up.
    async fn linked_attachment(
        &self,
        plan: &PlanUrl,
        url: &CidUrl,
    ) -> Result<Option<AttachmentInfo>, PlanSourceError>;
    /// One index, task or note URL at its current revision.
    async fn item(&self, url: &CidUrl) -> Result<ItemContent, PlanSourceError>;
    /// An attachment's bytes, refusing objects over `max_bytes`.
    async fn attachment(
        &self,
        url: &CidUrl,
        max_bytes: u64,
    ) -> Result<AttachmentBytes, PlanSourceError>;
}

/// Quote lines `start..=end` (1-based, inclusive) of a plan item's content.
pub fn plan_quote(content: &str, start: u32, end: u32) -> crate::error::Result<PlanQuote> {
    Ok(PlanQuote {
        start,
        end,
        text: crate::diff::quoted_lines(content, start, end)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const PLAN: &str = "cid:plan:pantheon%2Fdaedalus/ayLHiQ/plan-review-tooling";

    fn media(hash: &str) -> String {
        format!("cid:media:pantheon%2Fdaedalus/ayLHiQ/{hash}")
    }

    #[test]
    fn plan_url_accepts_only_canonical_index_urls() {
        let plan = PlanUrl::parse(PLAN).unwrap();
        assert_eq!(plan.to_string(), PLAN);
        for bad in [
            format!("{PLAN}/tasks/t1"),
            format!("{PLAN}/notes/n1"),
            media(HASH),
            "cid:plan:pantheon/daedalus/ayLHiQ/plan-review-tooling".into(),
            "https://example.com".into(),
        ] {
            assert!(PlanUrl::parse(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn plan_url_contains_its_own_items_only() {
        let plan = PlanUrl::parse(PLAN).unwrap();
        let task = CidUrl::parse(&format!("{PLAN}/tasks/t1")).unwrap();
        let other =
            CidUrl::parse("cid:plan:pantheon%2Fdaedalus/ayLHiQ/other-plan/tasks/t1").unwrap();
        assert!(plan.owns_item(plan.as_cid()));
        assert!(plan.owns_item(&task));
        assert!(!plan.owns_item(&other));
        assert!(!plan.owns_item(&CidUrl::parse(&media(HASH)).unwrap()));
    }

    #[test]
    fn plan_quote_takes_inclusive_line_ranges() {
        let content = "---\nid: t1\n---\nfirst\nsecond";
        let quote = plan_quote(content, 4, 5).unwrap();
        assert_eq!(quote.text, "first\nsecond");
        assert_eq!((quote.start, quote.end), (4, 5));
        assert!(plan_quote(content, 0, 1).is_err());
        assert!(plan_quote(content, 3, 2).is_err());
        assert!(plan_quote(content, 1, 6).is_err());
        let long = "x\n".repeat(300);
        assert!(plan_quote(&long, 1, 202).is_err());
        assert!(plan_quote(&long, 1, 201).is_ok());
        let wide = format!("{}\n", "y".repeat(20 * 1024));
        assert_eq!(plan_quote(&wide, 1, 1).unwrap_err().code, "resource_limit");
    }

    #[test]
    fn errors_map_to_typed_responses() {
        assert_eq!(
            Error::from(PlanSourceError::NotFound("x".into())).code,
            "plan_not_found"
        );
        assert_eq!(
            Error::from(PlanSourceError::Unavailable).code,
            "plan_store_unavailable"
        );
        let error = Error::from(PlanSourceError::InvalidPaths("a plan file is listed twice"));
        assert_eq!(
            (error.code, error.message),
            ("invalid_request", "a plan file is listed twice")
        );
    }
}
