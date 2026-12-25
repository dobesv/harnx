// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the plans bucket holds for a file plan.

use super::super::PlanSourceError;
use anyhow::Context as _;
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};

const RECORD_VERSION: u32 = 1;
/// Long enough that viewing a plan rarely writes.
const RENEW_AFTER: TimeDelta = TimeDelta::days(1);
/// With a short retention, a record is renewed once this fraction of it has passed.
const RENEW_FRACTION: i32 = 4;

#[derive(Serialize, Deserialize)]
pub(super) struct Record {
    v: u32,
    pub slug: String,
    /// Canonical paths, the index first.
    pub paths: Vec<String>,
    /// When the record was last written. Releases that didn't store this left it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    renewed_at: Option<DateTime<Utc>>,
}

impl Record {
    /// A record to be written now.
    pub(super) fn new(slug: String, paths: Vec<String>) -> Self {
        Self {
            v: RECORD_VERSION,
            slug,
            paths,
            renewed_at: Some(Utc::now()),
        }
    }

    pub(super) fn decode(value: &[u8]) -> anyhow::Result<Self> {
        let record: Self = serde_json::from_slice(value).context("unreadable plan record")?;
        anyhow::ensure!(
            record.v == RECORD_VERSION,
            "unknown plan record version {}",
            record.v
        );
        Ok(record)
    }

    /// Whether the record was last written longer than `after` ago. A time as far in the future
    /// counts too, or a clock that was set back would stop renewals until it caught up.
    pub(super) fn renewal_due(&self, after: TimeDelta) -> bool {
        self.renewed_at
            .is_none_or(|at| (Utc::now() - at).abs() > after)
    }
}

/// How old a record may get before it is renewed, in a bucket that keeps one for `retention`.
pub(super) fn renew_after(retention: TimeDelta) -> TimeDelta {
    RENEW_AFTER.min(retention / RENEW_FRACTION)
}

/// A plan's record as the bucket has it now.
pub(super) struct Stored {
    pub plan_url: String,
    pub key: String,
    pub revision: u64,
    pub record: Record,
}

pub(super) fn record_key(session: &str) -> String {
    format!("f.{session}")
}

pub(super) fn json(value: &impl Serialize) -> Result<Vec<u8>, PlanSourceError> {
    serde_json::to_vec(value).map_err(|error| PlanSourceError::Read(error.into()))
}
