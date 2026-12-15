// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which harnx sessions linked a pushed review. `reviews_link` writes a row per session; reply and
//! resolve require one, and submit delivery reads them to find the sessions to prompt.
//!
//! A row is only valid while its `generation` matches the review's current generation, so an
//! expired and reopened review never inherits sessions linked to the old one. Likewise it's only
//! valid for the session incarnation it was written for (`session_created_at`): a session deleted
//! and recreated under the same id must link again. Rows expire with review retention.

use super::{storage::ReviewBucket, unavailable};
use crate::error::Result;
use async_nats::jetstream::{
    self,
    kv::{self, Operation},
};
use harnx_nats_common::leader_reads;
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub const BUCKET: &str = "harnx_review_registrations";
const RECORD_BYTES: usize = 4 * 1024;

/// One session linked to one pushed review.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Registration {
    pub v: u32,
    /// The session's 64-hex storage key (`ToolInvocationContext::invoking_session_id`).
    pub storage_key: String,
    /// The short session id users see.
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The harnx cluster whose session KV holds the session (`__local__` for local workers).
    pub cluster: String,
    pub route: Route,
    /// Review generation at link time.
    pub generation: String,
    /// `SessionMetadata::created_at` of the session at link time. A session recreated under the
    /// same storage key has a different one, so it doesn't inherit this link.
    pub session_created_at: chrono::DateTime<chrono::Utc>,
    pub registered_at: String,
}

/// How to wake the session's worker when a review is submitted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Route {
    /// A frontend-local worker, notified on its own subject.
    Local { worker_id: String },
    /// Any worker of `cluster`.
    Cluster,
}

pub struct Registrations {
    bucket: ReviewBucket,
    js: jetstream::Context,
}

impl Registrations {
    pub async fn open(
        js: &jetstream::Context,
        replicas: usize,
        retention: Duration,
    ) -> anyhow::Result<Self> {
        let bucket = ReviewBucket::open(js, BUCKET, retention, RECORD_BYTES, replicas).await?;
        Ok(Self {
            bucket,
            js: js.clone(),
        })
    }

    /// `r.<repo_id>.pushed.<head_sha>.s.<storage_key>`; callers validate the parts.
    pub fn key(repo_id: u64, head_sha: &str, storage_key: &str) -> String {
        format!(
            "r.{repo_id}.pushed.{}.s.{storage_key}",
            head_sha.to_ascii_lowercase()
        )
    }

    /// Creates or replaces the session's row (relinking refreshes route and generation).
    pub async fn put(&self, repo_id: u64, head_sha: &str, row: &Registration) -> Result<()> {
        let value = serde_json::to_vec(row).map_err(|_| crate::error::Error::internal())?;
        self.bucket
            .kv
            .put(Self::key(repo_id, head_sha, &row.storage_key), value.into())
            .await
            .map_err(|_| unavailable())?;
        Ok(())
    }

    pub async fn get(
        &self,
        repo_id: u64,
        head_sha: &str,
        storage_key: &str,
    ) -> Result<Option<Registration>> {
        let entry = self
            .bucket
            .entry(&Self::key(repo_id, head_sha, storage_key))
            .await?;
        // Deletes and MaxAge expiry leave markers behind; those rows are gone.
        entry
            .filter(|entry| entry.operation == Operation::Put)
            .map(|entry| self.bucket.decode(&entry))
            .transpose()
    }

    /// Every row for one pushed head, whatever its generation; callers compare generations.
    /// A row written while the listing runs may be missing, the same as a link that lands just
    /// after a submit. Fails only when the keys can't be listed: a row that can't be read is
    /// logged and skipped, so it doesn't stop delivery to the others.
    pub async fn list(&self, repo_id: u64, head_sha: &str) -> Result<Vec<Registration>> {
        let filter = format!("{SUBJECT_PREFIX}{}*", Self::key(repo_id, head_sha, ""));
        let subjects = leader_reads::subjects(&self.js, &format!("KV_{BUCKET}"), &filter)
            .await
            .map_err(|_| unavailable())?;
        let keys = keys_of(subjects.keys());
        let entries =
            futures_util::future::join_all(keys.iter().map(|key| self.bucket.entry(key))).await;
        Ok(keys
            .iter()
            .zip(entries)
            .filter_map(|(key, entry)| self.row(key, entry))
            .collect())
    }

    /// The row in a live entry, or `None` for a deleted, unreadable or failed read.
    fn row(&self, key: &str, entry: Result<Option<kv::Entry>>) -> Option<Registration> {
        let entry = match entry {
            Ok(entry) => entry?,
            Err(error) => {
                eprintln!(
                    "harnx-review skipped registration {key}: read failed: {}",
                    error.message
                );
                return None;
            }
        };
        if entry.operation != Operation::Put {
            return None;
        }
        let row = self.bucket.decode(&entry).ok();
        if row.is_none() {
            eprintln!("harnx-review skipped unreadable registration {key}");
        }
        row
    }
}

/// Subject prefix of the bucket's keys: `$KV.` + [`BUCKET`] + `.`.
const SUBJECT_PREFIX: &str = "$KV.harnx_review_registrations.";

fn keys_of<'a>(subjects: impl Iterator<Item = &'a String>) -> Vec<String> {
    subjects
        .filter_map(|subject| subject.strip_prefix(SUBJECT_PREFIX))
        .map(str::to_owned)
        .collect()
}
