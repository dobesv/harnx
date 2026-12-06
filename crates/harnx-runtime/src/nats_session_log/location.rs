//! Which layout a session's log uses, as its metadata record says.
//!
//! A process that has not read a session's record takes it for a legacy
//! session and makes no request to find out: every log in this release is
//! legacy, and a legacy log keeps working without the metadata bucket. The
//! session's own `SESSION_<hash>` stream is tried first, and only when it
//! is missing is the record read ([`Freshness::Fresh`]). That rests on one
//! invariant: **a cohort session never has a `SESSION_<hash>` stream.**
//! Nothing creates one before a fresh read of the record says the session
//! is legacy, and a release that creates cohort sessions must refuse to
//! while a legacy stream exists for the storage key.
//!
//! Only fresh answers are cached. A record's location only changes when the
//! session is deleted and created again, and callers read it fresh at the
//! points where acting on a stale answer would do harm.
//!
//! Reads that overlap can finish in any order, so the cache keeps whichever
//! answer it can tell describes the later state. When both reads saw a
//! message in the same bucket, the higher KV revision is later; otherwise,
//! the read that started later wins. Revisions restart when the bucket is
//! re-created, and a key with no message has no revision, so neither can be
//! compared by revision. Ticket order is a guess, not a guarantee, and it is
//! wrong in these cases, each of which needs a session deleted and created
//! again, or the bucket deleted, while reads overlap:
//!
//! - After an eviction, a read that started later but was answered with
//!   older state can add a stale answer back.
//! - The bucket's creation time is read before the record, so a bucket
//!   re-created between the two pairs the old time with the new state.
//! - A bucket deleted, and not re-created, between two reads leaves them
//!   ordered by ticket alone.
//!
//! The `Fresh` reads before harm bound what a stale answer can do. Each
//! caller still gets the answer from its own read.

use crate::nats_admin::kv_bucket_missing;
use crate::nats_session_metadata::{
    metadata_key, recorded_session_log_location, SESSION_METADATA_BUCKET,
};
use crate::session_log_layout::CohortLocation;
use anyhow::{Context, Result};
use async_nats::jetstream::{
    self,
    context::{GetStreamError, GetStreamErrorKind, KeyValueError, KeyValueErrorKind},
    kv, ErrorCode,
};
use harnx_nats_common::leader_reads;
use harnx_nats_common::recovery::{retry_until, RECOVERY_TIMEOUT};
use indexmap::IndexMap;
use std::error::Error as _;
use std::sync::{LazyLock, Mutex, PoisonError};
use tokio::time::Instant;

/// Sessions whose answers one process keeps. A worker holds far fewer live
/// sessions than this; an evicted session costs one more KV read.
const CACHE_CAPACITY: usize = 4096;

static CACHE: LazyLock<Mutex<LocationCache>> =
    LazyLock::new(|| Mutex::new(LocationCache::new(CACHE_CAPACITY)));

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LogLocation {
    /// The session's log has its own `SESSION_<hash>` stream.
    Legacy,
    Cohort(CohortLocation),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Freshness {
    Cached,
    Fresh,
}

/// Where `storage_key`'s log lives. `Cached` answers from the process
/// cache, and with [`LogLocation::Legacy`], unconfirmed, for a session it
/// holds no record of, making no request either way. `Fresh` always reads
/// the metadata record from the KV leader and replaces the cached answer,
/// unless an overlapping read saw a later state.
pub(crate) async fn resolve(
    jetstream: &jetstream::Context,
    storage_key: &str,
    freshness: Freshness,
) -> Result<LogLocation> {
    let ticket = {
        let mut cache = lock_cache();
        if freshness == Freshness::Cached {
            return Ok(cache.answer(storage_key).unwrap_or(LogLocation::Legacy));
        }
        cache.issue_ticket()
    };
    // Boxed so that a cached answer, which makes no request, doesn't carry
    // the read's future.
    let observed = Box::pin(read(jetstream, storage_key, ticket)).await?;
    let location = observed.location.clone().unwrap_or(LogLocation::Legacy);
    lock_cache().remember(storage_key, observed);
    Ok(location)
}

/// Drop what this process knows about `storage_key`, as a new process
/// would start.
#[cfg(test)]
pub(crate) fn forget(storage_key: &str) {
    lock_cache().entries.shift_remove(storage_key);
}

fn lock_cache() -> std::sync::MutexGuard<'static, LocationCache> {
    // Every change to the cache is a single insert, removal or counter bump,
    // so a panic elsewhere while the lock was held can't leave it half-updated.
    CACHE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One leader read of a session's metadata key.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Observation {
    /// When the read started, in the cache's issue order.
    ticket: u64,
    /// The message read, the record or its deletion marker; `None` when
    /// neither the key nor the bucket has any message.
    message: Option<MessageVersion>,
    /// `None` when there is no record.
    location: Option<LogLocation>,
}

/// Where a message sits in the bucket's history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MessageVersion {
    /// The bucket stream's creation time, which tells a re-created bucket
    /// apart from the one its revisions restarted from.
    bucket_created: i128,
    revision: u64,
}

impl Observation {
    /// Whether this read saw a later state than `held`.
    fn supersedes(&self, held: &Observation) -> bool {
        match (self.message, held.message) {
            (Some(mine), Some(theirs)) if mine.bucket_created == theirs.bucket_created => {
                mine.revision > theirs.revision
            }
            _ => self.ticket > held.ticket,
        }
    }
}

async fn read(
    jetstream: &jetstream::Context,
    storage_key: &str,
    ticket: u64,
) -> Result<Observation> {
    let absent = |message| Observation {
        ticket,
        message,
        location: None,
    };
    // Open, never create: a process that only reads logs must not make the
    // bucket, and a missing bucket means no session has a record.
    let store = match jetstream.get_key_value(SESSION_METADATA_BUCKET).await {
        Ok(store) => store,
        Err(error) if kv_bucket_missing(&error) => return Ok(absent(None)),
        Err(error) => {
            return Err(error).with_context(|| {
                format!("Failed to open session metadata bucket '{SESSION_METADATA_BUCKET}'")
            })
        }
    };
    let key = metadata_key(storage_key);
    let entry = leader_reads::retry_transient(|| leader_reads::entry(&store, &key))
        .await
        .with_context(|| format!("Failed to read session metadata key '{key}'"))?;
    let Some(entry) = entry else {
        return Ok(absent(None));
    };
    let message = Some(MessageVersion {
        bucket_created: store.stream.cached_info().created.unix_timestamp_nanos(),
        revision: entry.revision,
    });
    if entry.operation != kv::Operation::Put {
        return Ok(absent(message));
    }
    let location = match recorded_session_log_location(&entry.value, storage_key)
        .with_context(|| format!("Failed to read the log location in '{key}'"))?
    {
        Some(cohort) => LogLocation::Cohort(cohort),
        None => LogLocation::Legacy,
    };
    Ok(Observation {
        location: Some(location),
        ..absent(message)
    })
}

/// A fresh [`resolve`] for an append, retrying a bucket open the broker
/// could not answer for now, as an append always retried opening its
/// stream. A missing bucket is an answer (legacy), not an error, and the
/// record read retries itself.
pub(crate) async fn resolve_fresh_for_append(
    jetstream: &jetstream::Context,
    storage_key: &str,
) -> Result<LogLocation> {
    retry_until(
        Instant::now() + RECOVERY_TIMEOUT,
        || resolve(jetstream, storage_key, Freshness::Fresh),
        bucket_unavailable,
    )
    .await
}

/// Whether a lookup failed opening the bucket in a way a repeat may fix.
// qual:allow(coupling, deh) reason: "The lookup error rides the anyhow boundary typed; the bucket open's failure is found by downcast, the house pattern."
fn bucket_unavailable(error: &anyhow::Error) -> bool {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<KeyValueError>())
        .is_some_and(bucket_open_transient)
}

/// Whether an open of the bucket may succeed when repeated: the request went
/// unanswered, or the cluster said the bucket's stream is unavailable for
/// now.
fn bucket_open_transient(error: &KeyValueError) -> bool {
    if error.kind() != KeyValueErrorKind::GetBucket {
        return false;
    }
    let Some(opening) = bucket_lookup_error(error) else {
        return false;
    };
    match opening.kind() {
        GetStreamErrorKind::Request => true,
        GetStreamErrorKind::JetStream(error) => {
            [ErrorCode::CLUSTER_NOT_AVAILABLE, ErrorCode::STREAM_OFFLINE]
                .contains(&error.error_code())
        }
        GetStreamErrorKind::EmptyName | GetStreamErrorKind::InvalidStreamName => false,
    }
}

/// The stream lookup a failed bucket open made.
// qual:allow(coupling, deh) reason: "async-nats keeps the failed stream lookup only as the bucket error's source."
fn bucket_lookup_error(error: &KeyValueError) -> Option<&GetStreamError> {
    error.source()?.downcast_ref::<GetStreamError>()
}

/// Answers by storage key, evicting the oldest-inserted key when full.
struct LocationCache {
    capacity: usize,
    entries: IndexMap<String, Observation>,
    /// The last ticket issued.
    issued: u64,
    /// The latest ticket among evicted entries. A read that started at or
    /// before it may be older than an answer the cache has forgotten, so it
    /// can't add a key back.
    evicted_up_to: u64,
}

impl LocationCache {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            entries: IndexMap::new(),
            issued: 0,
            evicted_up_to: 0,
        }
    }

    fn issue_ticket(&mut self) -> u64 {
        self.issued += 1;
        self.issued
    }

    /// The cached location, if a record was seen. Absence is never answered
    /// from here: a log can be opened before its session's record is
    /// created, and the record's layout must win once it exists. A session
    /// with no answer here is taken for legacy until its stream is missing.
    fn answer(&self, storage_key: &str) -> Option<LogLocation> {
        self.entries.get(storage_key)?.location.clone()
    }

    /// Keep `observed` if it saw a later state than the answer held for its
    /// key. Absent answers are kept too, so a slower read of the record they
    /// replaced can't bring it back.
    fn remember(&mut self, storage_key: &str, observed: Observation) {
        let newer = match self.entries.get(storage_key) {
            Some(held) => observed.supersedes(held),
            None => observed.ticket > self.evicted_up_to,
        };
        if !newer {
            return;
        }
        self.entries.insert(storage_key.to_owned(), observed);
        if self.entries.len() > self.capacity {
            if let Some((_, evicted)) = self.entries.shift_remove_index(0) {
                self.evicted_up_to = self.evicted_up_to.max(evicted.ticket);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUCKET: i128 = 1;

    fn location(stream: &str) -> LogLocation {
        LogLocation::Cohort(CohortLocation {
            stream: stream.into(),
            prefix: "p".into(),
            incarnation: "i".into(),
            closed: false,
        })
    }

    fn version(bucket_created: i128, revision: u64) -> Option<MessageVersion> {
        Some(MessageVersion {
            bucket_created,
            revision,
        })
    }

    fn record(ticket: u64, revision: u64, stream: &str) -> Observation {
        Observation {
            ticket,
            message: version(BUCKET, revision),
            location: Some(location(stream)),
        }
    }

    fn deleted(ticket: u64, revision: u64) -> Observation {
        Observation {
            ticket,
            message: version(BUCKET, revision),
            location: None,
        }
    }

    fn no_message(ticket: u64) -> Observation {
        Observation {
            ticket,
            message: None,
            location: None,
        }
    }

    #[test]
    fn an_earlier_read_stored_last_does_not_replace_a_re_created_record() {
        // The first read saw A; the session was deleted and created again,
        // and a later read saw B and was stored first.
        let mut cache = LocationCache::new(4);
        cache.remember("k", record(2, 8, "b"));
        cache.remember("k", record(1, 5, "a"));
        assert_eq!(cache.answer("k"), Some(location("b")));
    }

    #[test]
    fn a_read_that_saw_no_message_blocks_an_earlier_read_of_the_record() {
        // The record's deletion marker had expired by the time the later
        // read was answered.
        let mut cache = LocationCache::new(4);
        cache.remember("k", no_message(2));
        cache.remember("k", record(1, 5, "a"));
        assert_eq!(cache.answer("k"), None);

        // The same with the bucket gone, after the record was cached.
        let mut cache = LocationCache::new(4);
        cache.remember("k", record(1, 5, "a"));
        cache.remember("k", no_message(2));
        assert_eq!(cache.answer("k"), None);
    }

    #[test]
    fn a_later_revision_wins_over_a_later_ticket() {
        // The read issued first was answered after the record changed; the
        // read issued second was answered before.
        let mut cache = LocationCache::new(4);
        cache.remember("k", record(2, 5, "a"));
        cache.remember("k", record(1, 8, "b"));
        assert_eq!(cache.answer("k"), Some(location("b")));

        // A deletion marker is a revision too.
        cache.remember("k", deleted(3, 9));
        cache.remember("k", record(4, 8, "b"));
        assert_eq!(cache.answer("k"), None);
    }

    #[test]
    fn a_re_created_bucket_is_ordered_by_ticket() {
        // Revisions restart in a new bucket, so B's lower revision is not
        // older than A's.
        let mut cache = LocationCache::new(4);
        cache.remember("k", record(1, 500, "a"));
        cache.remember(
            "k",
            Observation {
                ticket: 2,
                message: version(BUCKET + 1, 3),
                location: Some(location("b")),
            },
        );
        assert_eq!(cache.answer("k"), Some(location("b")));
    }

    #[test]
    fn the_oldest_key_is_evicted_when_full() {
        let mut cache = LocationCache::new(2);
        cache.remember("a", record(1, 1, "a"));
        cache.remember("b", record(2, 2, "b"));
        cache.remember("a", record(3, 3, "a2"));
        cache.remember("c", record(4, 4, "c"));
        assert_eq!(cache.answer("a"), None);
        assert!(cache.answer("b").is_some() && cache.answer("c").is_some());
        assert_eq!(cache.entries.len(), 2);
    }

    fn bucket_error(opening: GetStreamErrorKind) -> KeyValueError {
        KeyValueError::with_source(KeyValueErrorKind::GetBucket, GetStreamError::new(opening))
    }

    fn server(code: ErrorCode) -> GetStreamErrorKind {
        GetStreamErrorKind::JetStream(
            serde_json::from_value(serde_json::json!({
                "code": 503,
                "err_code": code.0,
                "description": "unavailable",
            }))
            .unwrap(),
        )
    }

    #[test]
    fn an_append_retries_a_bucket_open_only_while_the_cluster_cannot_answer() {
        for transient in [
            GetStreamErrorKind::Request,
            server(ErrorCode::CLUSTER_NOT_AVAILABLE),
            server(ErrorCode::STREAM_OFFLINE),
        ] {
            let lookup = anyhow::Error::new(bucket_error(transient)).context("open the bucket");
            assert!(bucket_unavailable(&lookup));
        }
        // A missing bucket is an answer, found before the classifier runs.
        let missing = bucket_error(server(ErrorCode::STREAM_NOT_FOUND));
        assert!(kv_bucket_missing(&missing));
        assert!(!bucket_open_transient(&missing));
        assert!(!bucket_open_transient(&bucket_error(
            GetStreamErrorKind::InvalidStreamName
        )));
        assert!(!bucket_open_transient(&KeyValueError::new(
            KeyValueErrorKind::InvalidStoreName
        )));
    }

    #[test]
    fn a_read_older_than_an_eviction_does_not_add_the_key_back() {
        let mut cache = LocationCache::new(1);
        cache.remember("a", record(2, 8, "b"));
        cache.remember("x", record(3, 1, "x"));
        assert_eq!(cache.answer("a"), None);

        // Started before the evicted answer was read.
        cache.remember("a", record(1, 5, "a"));
        assert_eq!(cache.answer("a"), None);

        cache.remember("a", record(4, 8, "b"));
        assert_eq!(cache.answer("a"), Some(location("b")));
    }
}
