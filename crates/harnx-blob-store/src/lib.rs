//! NATS-backed blob storage for attachments and plans.
//!
//! This crate provides data access for `cid:` URLs over NATS:
//! - Media object store operations
//! - Storing a local file as media (`file_attachment`)
//! - Plans document models and revision-CAS KV operations
//! - Plan document markdown rendering (`render`)
//! - GitHub pull request watch records (`pr_watches`)
//! - Unified resolution (`resolve`) for canonical `cid:media:` and `cid:plan:` URLs
//! - Activity touch (rate-limited)
//! - Owner deletion
//!
//! ## Crate Layering
//!
//! Tool servers depend on `harnx-blob-store` which depends on:
//! - `harnx-core` (types, no I/O)
//! - `harnx-nats-common` (NATS connection helpers)
//! - `async-nats` (NATS client)
//!
//! `harnx-blob-store` MUST NOT depend on `harnx-runtime` or `harnx-toolset-server`.

mod activity;
mod delete;
pub mod file_attachment;
mod kv_bucket;
mod limits;
pub mod media;
pub mod plans;
pub mod pr_watches;
mod resolve;

pub use activity::{touch_activity, ActivityGuard};
pub use delete::delete_owner;
pub use file_attachment::FileAttachmentStore;
pub use limits::BlobTooLarge;
pub use media::{
    ensure_attachments_bucket as create_or_open_attachments_bucket, get_media,
    optional_attachments_bucket, put_media, session_attachment_summary, SessionAttachmentSummary,
    ATTACHMENTS_BUCKET,
};
pub use plans::{
    ensure_plans_bucket, optional_plans_bucket, session_plan_summary, SessionPlanSummary,
    PLAN_BUCKET,
};
pub use resolve::{resolve, resolve_bounded, ResolvedBlob};

use harnx_core::cid_url::{CidUrl, SessionRef};

/// Build a CidUrl for media from a SessionRef and hash.
pub fn media_cid_url(session: &SessionRef, hash: &str) -> CidUrl {
    CidUrl::Media {
        session: session.clone(),
        hash: hash.to_string(),
    }
}
