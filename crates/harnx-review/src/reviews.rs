// SPDX-License-Identifier: MIT OR Apache-2.0

//! Shared current-state reviews. Storage revisions are concurrency tokens, never delivery cursors.

pub mod agent_view;
pub mod api;
pub mod bucket;
pub mod cursor;
mod events;
pub(crate) mod feedback;
pub mod idempotency;
pub mod ledger;
pub mod model;
mod mutation;
pub(crate) mod projection;
mod public_view;
pub mod registrations;
mod storage;
pub mod store;
mod submission;
mod threads;
mod validation;
mod viewed;

pub(crate) use config::RETENTION_SECONDS;
pub use config::{ReviewOptions, ReviewPolicy, SubmissionReviews};
pub use events::ReviewEvents;
pub use store::ReviewStore;
mod config;

use crate::error::Error;
use axum::http::StatusCode;

fn conflict() -> Error {
    Error::new(
        StatusCode::CONFLICT,
        "review_conflict",
        "review changed; retain editor text, refetch and confirm again",
    )
}
fn gone() -> Error {
    Error::new(
        StatusCode::GONE,
        "review_expired",
        "review generation expired; retain editor text and reopen review",
    )
}
pub(crate) fn unavailable() -> Error {
    Error::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "review_unavailable",
        "review storage unavailable; outcome may be unknown, refetch before retrying",
    )
}
fn random_id() -> crate::error::Result<String> {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut bytes = [0u8; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| Error::internal())?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
fn digest(value: &impl serde::Serialize) -> crate::error::Result<String> {
    use sha2::{Digest, Sha256};
    let mut value = serde_json::to_value(value).map_err(|_| Error::internal())?;
    value.sort_all_objects();
    let bytes = serde_json::to_vec(&value).map_err(|_| Error::internal())?;
    Ok(Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}
