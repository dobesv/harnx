//! The stored record, its key and its encoding.

use anyhow::{bail, Context, Result};
use async_nats::jetstream::kv;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Envelope version written by this build; other versions are refused.
pub const RECORD_VERSION: u32 = 1;

/// Largest serialized record a write accepts. The broker's default payload
/// cap is 1 MiB; this leaves room for the KV headers.
pub const MAX_RECORD_BYTES: usize = 768 * 1024;

/// A batch of events that was staged for delivery but not yet committed.
///
/// The poller writes it together with the schedule it wants after delivery,
/// delivers `text` under the admission id derived from the watch's
/// `generation` and `batch_seq`, then commits it. Whatever crashes in
/// between, the next wake finds the batch here and finishes it once.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PendingBatch {
    pub batch_seq: u64,
    pub text: String,
    /// Opaque cursors to apply when the batch commits.
    pub cursors_after: Value,
    /// The watch is deleted instead of committed once this batch is delivered.
    pub terminal: bool,
    pub last_activity_at_after: DateTime<Utc>,
    pub next_poll_at_after: DateTime<Utc>,
}

/// One stored watch.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PrWatch {
    pub version: u32,
    /// The session's storage key (`ToolInvocationContext::invoking_session_id`).
    pub storage_key: String,
    /// The short session id users see.
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// `SessionMetadata::created_at` of the session when it registered. A
    /// session recreated under the same id has a different one, which is how
    /// a stale watch is told from a live one.
    pub session_created_at: DateTime<Utc>,
    pub owner: String,
    pub repo: String,
    pub number: u64,
    pub pr_url: String,
    /// How to reach the session's worker, owned by the session-delivery crate.
    pub route: Value,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    /// Random per new record. A new watch never shares one with an old watch
    /// of the same session and pull request, so admission ids never collide.
    pub generation: String,
    /// Sequence number of the next batch to stage.
    pub batch_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<PendingBatch>,
    /// Opaque, caller-versioned record of what was already reported.
    pub cursors: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub last_activity_at: DateTime<Utc>,
    pub next_poll_at: DateTime<Utc>,
}

impl PrWatch {
    /// The KV key this record is stored under.
    pub fn key(&self) -> String {
        watch_key(&self.storage_key, &self.owner, &self.repo, self.number)
    }
}

/// A record with the KV revision to pass back to a checked write.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredPrWatch {
    pub watch: PrWatch,
    pub revision: u64,
}

/// Why a write did not happen.
#[derive(Debug)]
pub enum WriteError {
    /// The record changed (or vanished) since the revision the caller holds.
    Conflict,
    /// The write could not be made or confirmed; it may be retried later.
    Unavailable(anyhow::Error),
}

impl std::fmt::Display for WriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Conflict => f.write_str("PR watch changed since it was read"),
            Self::Unavailable(error) => write!(f, "PR watch storage unavailable: {error:#}"),
        }
    }
}

impl std::error::Error for WriteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Conflict => None,
            Self::Unavailable(error) => Some(error.as_ref()),
        }
    }
}

pub(super) fn unavailable(error: impl Into<anyhow::Error>) -> WriteError {
    WriteError::Unavailable(error.into())
}

/// The key of one watch: `w.<storage_key>.<hex16(sha256("owner/repo#number"))>`.
///
/// Callers pass the canonical `owner` and `repo` (as GitHub reports them);
/// the hash is case sensitive. `storage_key` must be non-empty and made of
/// `[A-Za-z0-9_-]`, as an attested session id always is.
pub fn watch_key(storage_key: &str, owner: &str, repo: &str, number: u64) -> String {
    let digest = harnx_core::crypto::sha256(&format!("{owner}/{repo}#{number}"));
    format!("w.{storage_key}.{}", &digest[..16])
}

/// Refuse a storage key that could add subject tokens or wildcards to a key.
pub(super) fn check_storage_key(storage_key: &str) -> Result<()> {
    let valid = !storage_key.is_empty()
        && storage_key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');
    if !valid {
        bail!("invalid session storage key for a PR watch: {storage_key:?}");
    }
    Ok(())
}

pub(super) fn encode(watch: &PrWatch) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(watch).context("serialize PR watch")?;
    if bytes.len() > MAX_RECORD_BYTES {
        bail!(
            "PR watch record is {} bytes, over the {MAX_RECORD_BYTES} byte limit",
            bytes.len()
        );
    }
    Ok(bytes)
}

pub(super) fn decode(key: &str, entry: &kv::Entry) -> Result<StoredPrWatch> {
    let watch: PrWatch =
        serde_json::from_slice(&entry.value).with_context(|| format!("decode PR watch {key}"))?;
    if watch.version != RECORD_VERSION {
        bail!(
            "PR watch {key} has unsupported version {} (this build reads {RECORD_VERSION})",
            watch.version
        );
    }
    if watch.key() != key {
        bail!("PR watch {key} holds a record for {}", watch.key());
    }
    Ok(StoredPrWatch {
        watch,
        revision: entry.revision,
    })
}
