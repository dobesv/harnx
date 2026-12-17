//! The stored record, its key and its encoding.

use anyhow::{bail, Context, Result};
use async_nats::jetstream::kv;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Envelope version written by this build; other versions are refused.
///
/// Additive optional fields (`#[serde(default, skip_serializing_if = "Option::is_none")]`)
/// keep `RECORD_VERSION` at `1` instead of bumping it: bumping rejects all newly
/// written records on older replicas, whereas keeping `1` lets older builds
/// continue serving number-keyed watches and skip only records in the new shape.
pub const RECORD_VERSION: u32 = 1;

/// Largest serialized record a write accepts. The broker's default payload
/// cap is 1 MiB; this leaves room for the KV headers.
pub const MAX_RECORD_BYTES: usize = 768 * 1024;

/// Hex digits of the SHA-256 digest that end a watch key.
const KEY_HASH_LEN: usize = 16;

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

/// The pull requests a branch watch follows: those opened from `head_owner:branch`,
/// optionally only into `base`.
///
/// `head_owner` is compared case-insensitively (GitHub logins are), while `branch` and
/// `base` are taken exactly as given.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchTarget {
    pub head_owner: String,
    pub branch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

/// What [`PrWatches::bind_checked`](super::PrWatches::bind_checked) writes into a
/// waiting branch watch once its pull request is found.
#[derive(Clone, Debug, PartialEq)]
pub struct Binding {
    pub number: u64,
    pub pr_url: String,
    /// Cursors before the staged batch (what was already reported: usually nothing).
    pub cursors: Value,
    /// The opening batch, staged in the same write so a crash before delivery
    /// replays it under the same admission id. Its `batch_seq` must be the
    /// record's current one.
    pub pending: PendingBatch,
}

/// One stored watch.
///
/// A watch is either bound to one pull request (`number` and `pr_url` set) or,
/// when it has a [`BranchTarget`], may still be waiting for a pull request to
/// be opened on that branch. A record with neither a branch nor a number is
/// invalid and never stored or read.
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
    /// Set for a branch watch; the key then derives from it, so binding the
    /// watch to a pull request never moves the record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<BranchTarget>,
    /// The watched pull request; `None` while a branch watch waits for one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u64>,
    /// Set together with `number`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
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
    /// The KV key this record is stored under: the branch key for a branch
    /// watch (bound or not), otherwise the pull request number key.
    ///
    /// Every read, rewrite and delete of a stored watch goes through this key
    /// rather than re-deriving one from `number`. A record that breaks the
    /// invariant (see [`PrWatch::check`]) can't be written or read, so its key
    /// only matters in memory; it gets the number key of pull request 0.
    pub fn key(&self) -> String {
        match &self.branch {
            Some(target) => branch_watch_key(&self.storage_key, &self.owner, &self.repo, target),
            None => watch_key(
                &self.storage_key,
                &self.owner,
                &self.repo,
                self.number.unwrap_or_default(),
            ),
        }
    }

    /// The bound pull request's number and URL, or `None` while waiting.
    pub fn pull_request(&self) -> Option<(u64, &str)> {
        Some((self.number?, self.pr_url.as_deref()?))
    }

    /// Whether this is a branch watch still waiting for its pull request.
    pub fn is_waiting(&self) -> bool {
        self.number.is_none()
    }

    /// Check the record's invariant: `number` and `pr_url` are set together,
    /// and a watch without a branch target has them.
    pub fn check(&self) -> Result<()> {
        if self.number.is_some() != self.pr_url.is_some() {
            bail!("PR watch has a pull request number or URL without the other");
        }
        if self.branch.is_none() && self.number.is_none() {
            bail!("PR watch has neither a branch nor a pull request");
        }
        Ok(())
    }

    /// This waiting branch watch bound to a pull request, with the opening
    /// batch staged. Refuses a watch that isn't waiting or a batch staged
    /// under another sequence number.
    pub fn bound(&self, binding: Binding) -> Result<Self> {
        if self.branch.is_none() || !self.is_waiting() {
            bail!("PR watch {} is not waiting for a pull request", self.key());
        }
        if binding.pending.batch_seq != self.batch_seq {
            bail!(
                "opening batch {} staged on PR watch {} at batch {}",
                binding.pending.batch_seq,
                self.key(),
                self.batch_seq
            );
        }
        Ok(Self {
            number: Some(binding.number),
            pr_url: Some(binding.pr_url),
            cursors: binding.cursors,
            next_poll_at: binding.pending.next_poll_at_after,
            last_error: None,
            pending: Some(binding.pending),
            ..self.clone()
        })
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
    format!("w.{storage_key}.{}", &digest[..KEY_HASH_LEN])
}

/// The key of one branch watch: `w.<storage_key>.<hex16(sha256(identity))>`,
/// where the identity is the compact JSON array
/// `["branch-watch","<owner>/<repo>","<head_owner lowercased>","<branch>",<base or null>]`.
///
/// JSON quoting keeps any branch or base text (dots, slashes, quotes, commas)
/// from running into the next field, and the array form can't equal the
/// `owner/repo#number` string a pull request key hashes. `owner` and `repo`
/// are the canonical names, hashed case-sensitively as in [`watch_key`].
pub fn branch_watch_key(
    storage_key: &str,
    owner: &str,
    repo: &str,
    target: &BranchTarget,
) -> String {
    let identity = Value::from(vec![
        Value::from("branch-watch"),
        Value::from(format!("{owner}/{repo}")),
        Value::from(target.head_owner.to_lowercase()),
        Value::from(target.branch.as_str()),
        target.base.as_deref().map_or(Value::Null, Value::from),
    ]);
    let digest = harnx_core::crypto::sha256(&identity.to_string());
    format!("w.{storage_key}.{}", &digest[..KEY_HASH_LEN])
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

/// Refuse anything but a well-formed watch key, `w.<storage_key>.<16 hex digits>`.
pub(super) fn check_watch_key(key: &str) -> Result<()> {
    let parts = key
        .strip_prefix("w.")
        .and_then(|rest| rest.split_once('.'))
        .filter(|(_, hash)| {
            hash.len() == KEY_HASH_LEN
                && hash
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        });
    let Some((storage_key, _)) = parts else {
        bail!("invalid PR watch key: {key:?}");
    };
    check_storage_key(storage_key)
}

pub(super) fn encode(watch: &PrWatch) -> Result<Vec<u8>> {
    watch.check()?;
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
    watch
        .check()
        .with_context(|| format!("PR watch {key} is invalid"))?;
    if watch.key() != key {
        bail!("PR watch {key} holds a record for {}", watch.key());
    }
    Ok(StoredPrWatch {
        watch,
        revision: entry.revision,
    })
}
