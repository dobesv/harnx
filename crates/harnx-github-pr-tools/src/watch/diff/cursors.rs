// SPDX-License-Identifier: MIT OR Apache-2.0

//! Per-watch cursors, stored as opaque versioned JSON.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;

/// The cursor format version this build writes and reads.
pub const CURSOR_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursors {
    pub version: u32,
    /// Issue comments seen (delivered or own).
    #[serde(default)]
    pub seen_comments: BTreeSet<u64>,
    #[serde(default)]
    pub seen_review_comments: BTreeSet<u64>,
    /// Submitted reviews seen. Pending reviews are never added.
    #[serde(default)]
    pub seen_reviews: BTreeSet<u64>,
    /// Failing check runs already reported.
    #[serde(default)]
    pub reported_check_runs: BTreeSet<u64>,
    /// Failing commit statuses already reported.
    #[serde(default)]
    pub reported_statuses: BTreeSet<u64>,
    /// A conflict was reported; cleared when GitHub says `mergeable: true`.
    #[serde(default)]
    pub conflict_reported: bool,
    /// The terminal (merged/closed) event was produced.
    #[serde(default)]
    pub terminal: bool,
    /// The last definite `mergeable` value (`null` keeps it).
    #[serde(default)]
    pub last_mergeable: Option<bool>,
    #[serde(default)]
    pub fingerprint: Option<String>,
}

impl Default for Cursors {
    fn default() -> Self {
        Self {
            version: CURSOR_VERSION,
            seen_comments: BTreeSet::new(),
            seen_review_comments: BTreeSet::new(),
            seen_reviews: BTreeSet::new(),
            reported_check_runs: BTreeSet::new(),
            reported_statuses: BTreeSet::new(),
            conflict_reported: false,
            terminal: false,
            last_mergeable: None,
            fingerprint: None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CursorError {
    #[error("unsupported cursor version {0}")]
    Version(u32),
    #[error("malformed cursors: {0}")]
    Malformed(#[from] serde_json::Error),
}

impl Cursors {
    /// Read stored cursors. Another version is an error, so the caller can re-baseline.
    pub fn from_value(value: Value) -> Result<Self, CursorError> {
        let cursors: Self = serde_json::from_value(value)?;
        (cursors.version == CURSOR_VERSION)
            .then_some(())
            .ok_or(CursorError::Version(cursors.version))?;
        Ok(cursors)
    }
}
