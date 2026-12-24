//! Which layout a session's log uses, as its metadata record says.
//!
//! A process that has not read a session's record takes it for a legacy
//! session and makes no request to find out, so a legacy log keeps working
//! without the metadata bucket. The session's own `SESSION_<hash>` stream
//! is tried first, and only when it is missing is the record read
//! ([`Freshness::Fresh`]). That rests on one invariant: **a cohort session
//! never has a `SESSION_<hash>` stream.** Nothing creates one before a
//! fresh read of the record says the session is legacy, and creation
//! writes no cohort record for a storage key whose own stream exists: the
//! session is created legacy instead.
//!
//! Once a deleted cohort session's record is purged, a fresh read says
//! legacy too. A process that knew the session as cohort remembers that
//! beside the absent answer, and creates no stream of its own for it while
//! it does, nor while the cache names a cohort location, which makes a
//! caller's legacy answer stale ([`known_cohort`]). A process that never
//! read the record, or whose cache has evicted it, finds the purge's
//! deletion marker instead: before creating a session's own stream it reads
//! the record ([`record_state`]), and a marker at the record's key refuses
//! the session as deleted, whatever its layout was. The marker lasts an
//! hour, or for good in a bucket that doesn't allow per-message TTLs. After
//! it expires, such a process can't tell a deleted session from a log that
//! never had a record, and creates the stream, which is left to the
//! orphan-stream cleanup. A session created again writes a record over the
//! marker, and gets its stream as before.
//!
//! Only fresh answers are cached. A record's location only changes when the
//! session is deleted and created again, and callers read it fresh at the
//! points where acting on a stale answer would do harm.
//!
//! Answers are kept per server: by the id of the server the connection is
//! on, and the storage key. A storage key names no cluster, and one process
//! can hold connections to several, so the same agent and session ID on two
//! clusters are two sessions; what one cluster's record says must not
//! answer for the other. Two clusters never share a server id, and every
//! connection to one server shares its answers, so a process that opens a
//! connection per request still finds them. Everything said here of what a
//! process knows holds per server. On a cluster of N servers a session's
//! answer is learned once per server a connection lands on, and a server
//! restart, which gives it a new id, starts its sessions cold, as a new
//! process does; the old server's answers are left to be evicted. A
//! connection with no server id yet, before its first connect completes,
//! neither reads nor writes the cache.
//!
//! The server id does not separate two accounts, JetStream domains or API
//! prefixes on one server: they share answers. harnx does not use more than
//! one of these per server, and every path that creates a stream reads the
//! record through its own context first.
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
use std::collections::{HashMap, VecDeque};
use std::error::Error as _;
use std::future::Future;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use tokio::time::Instant;

/// Answers one process keeps, across all the servers it connects to. They
/// are keyed by server and storage key, so on a three-server cluster one
/// session can hold three entries. Every operation on a cohort session whose
/// entry was evicted costs a lookup of its missing own stream and a record
/// read, so the cache is sized well above what a worker holds live. An entry
/// is a storage key and a location, about 300 bytes, plus a pointer to its key
/// in the eviction order, so a full cache is about 5 MB.
const CACHE_CAPACITY: usize = 16384;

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

/// Where `storage_key`'s log lives. `Cached` answers from what the process
/// cache holds for the server `jetstream` is connected to, and with
/// [`LogLocation::Legacy`], unconfirmed, for a session it holds no record
/// of, making no request either way. `Fresh` always reads the metadata
/// record from the KV leader and replaces the cached answer, unless an
/// overlapping read saw a later state.
pub(crate) async fn resolve(
    jetstream: &jetstream::Context,
    storage_key: &str,
    freshness: Freshness,
) -> Result<LogLocation> {
    if freshness == Freshness::Cached {
        let answer = cache_key(jetstream, storage_key).and_then(|key| lock_cache().answer(&key));
        return Ok(answer.unwrap_or(LogLocation::Legacy));
    }
    // Boxed so that a cached answer, which makes no request, doesn't carry
    // the read's future.
    let state = Box::pin(record_state(jetstream, storage_key)).await?;
    Ok(match state {
        RecordState::Live(location) => location,
        RecordState::Deleted | RecordState::Never => LogLocation::Legacy,
    })
}

/// What a fresh read of a session's record found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RecordState {
    /// A record, naming this layout.
    Live(LogLocation),
    /// No record, and the newest message at its key is a deletion marker.
    Deleted,
    /// No record and no marker: never created, or the marker has expired,
    /// or there is no bucket.
    Never,
}

/// Read the record fresh, cache the answer as `resolve(.., Fresh)` does, and
/// say which of [`RecordState`] it found. Unlike `resolve`, this tells a
/// session whose record was deleted from one that never had one, for as long
/// as the deletion marker stays in the bucket.
pub(super) async fn record_state(
    jetstream: &jetstream::Context,
    storage_key: &str,
) -> Result<RecordState> {
    let ticket = lock_cache().issue_ticket();
    let observed = read(jetstream, storage_key, ticket).await?;
    let state = observed.state();
    // Taken once the read has an answer, so a client that connected during
    // the read keeps the answer under the server that gave it.
    if let Some(key) = cache_key(jetstream, storage_key) {
        lock_cache().remember(key, observed);
    }
    Ok(state)
}

/// Drop what this process knows about `storage_key`, on every server, as a
/// new process would start.
#[cfg(test)]
pub(crate) fn forget(storage_key: &str) {
    lock_cache().forget(storage_key);
}

/// The server an answer was read from. Two clusters never share a server
/// id, so one cluster's answer never answers for another; connections to
/// the same server share answers. On a cluster of N servers a session's
/// answer is learned once per server, and a restarted server has a new id,
/// so its sessions start cold.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct ServerId(String);

impl ServerId {
    /// `None` for the empty id a client reports before its first connect
    /// completes: nothing yet says which cluster it is on.
    fn known(id: String) -> Option<Self> {
        (!id.is_empty()).then_some(Self(id))
    }
}

/// The server `jetstream` is connected to now, from the last `INFO` it
/// sent; makes no request.
pub(super) fn server_id(jetstream: &jetstream::Context) -> Option<ServerId> {
    ServerId::known(jetstream.client().server_info().server_id)
}

/// A session's storage key names no cluster, and one process can hold
/// connections to several, so each answer is kept for the server it was
/// read from.
type CacheKey = (ServerId, String);

/// The cache key for `storage_key` on `jetstream`'s server, `None` while
/// the client has no server id, when the cache is neither read nor written.
fn cache_key(jetstream: &jetstream::Context, storage_key: &str) -> Option<CacheKey> {
    Some((server_id(jetstream)?, storage_key.to_owned()))
}

/// What this process knows of a session as a cohort one, which a
/// caller holding a legacy answer must not give a stream of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KnownCohort {
    /// The cache holds an absent answer that followed a cohort one: the
    /// session's record is gone, and its transcript was deleted.
    Deleted,
    /// The cache names a cohort location, so a caller's legacy answer is
    /// stale: the session was created again as a cohort one meanwhile.
    Located,
}

/// What the cache knows of `storage_key` as a cohort session, as read from
/// the server `jetstream` is connected to, `None` when nothing. A caller's
/// fresh read can say legacy for such a session: after its record was
/// purged, or before another read from the server saw it created again as a
/// cohort one. Either way it never had a stream of its own and must not be
/// given one. Makes no request, and is forgotten with the rest of the
/// session's entry when the cache evicts it.
pub(super) fn known_cohort(
    jetstream: &jetstream::Context,
    storage_key: &str,
) -> Option<KnownCohort> {
    let key = cache_key(jetstream, storage_key)?;
    lock_cache().known_cohort(&key)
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
    /// Set only on an absent answer, by [`LocationCache::remember`], when
    /// the answer it replaced was a cohort location or was itself absent
    /// with this set: the session's record is gone, and this process knew
    /// the session as a cohort one.
    after_cohort: bool,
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
    /// What this read found of the record.
    fn state(&self) -> RecordState {
        match (&self.location, self.message) {
            (Some(location), _) => RecordState::Live(location.clone()),
            (None, Some(_)) => RecordState::Deleted,
            (None, None) => RecordState::Never,
        }
    }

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

/// Context on the error for a stored record whose log location can't be read,
/// so that callers can tell it from a broker that didn't answer.
#[derive(Debug)]
struct UnreadableRecord {
    key: String,
}

// qual:allow(dry, boilerplate) reason: "One Display impl for an error context; this crate has no derive dependency for it."
impl std::fmt::Display for UnreadableRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Failed to read the log location in '{}'", self.key)
    }
}

/// Whether `error` says the broker answered with a record that names no
/// usable location: asking again gets the same record.
pub(super) fn record_unreadable(error: &anyhow::Error) -> bool {
    error.is::<UnreadableRecord>()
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
        after_cohort: false,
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
        .with_context(|| UnreadableRecord { key: key.clone() })?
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
    while_bucket_unavailable(|| resolve(jetstream, storage_key, Freshness::Fresh)).await
}

/// [`record_state`] for a path about to create the session's own stream,
/// with the same retry. Creating a stream used not to open the bucket at
/// all, so a broker that can't answer for the bucket for a moment, as while
/// it restarts, must not fail a creation that the next attempt would make.
pub(super) async fn record_state_for_creation(
    jetstream: &jetstream::Context,
    storage_key: &str,
) -> Result<RecordState> {
    while_bucket_unavailable(|| record_state(jetstream, storage_key)).await
}

/// Repeat a record read for the recovery window while it fails opening the
/// bucket in a way a repeat may fix. Any other failure is returned at once.
async fn while_bucket_unavailable<T, F, Fut>(read: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    retry_until(Instant::now() + RECOVERY_TIMEOUT, read, bucket_unavailable).await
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

/// Answers by server and storage key, evicting the oldest-inserted key
/// when full. Eviction runs under the process-wide lock on every insert of
/// a new key into a full cache, so it takes constant time.
struct LocationCache {
    capacity: usize,
    entries: HashMap<Arc<CacheKey>, Observation>,
    /// The keys of `entries`, each once, in the order they were first
    /// inserted: replacing an answer keeps its key's place, and a key
    /// removed and inserted again goes to the back.
    order: VecDeque<Arc<CacheKey>>,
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
            entries: HashMap::new(),
            order: VecDeque::new(),
            issued: 0,
            evicted_up_to: 0,
        }
    }

    /// Drop every server's answer for `storage_key`.
    #[cfg(test)]
    fn forget(&mut self, storage_key: &str) {
        self.entries.retain(|held, _| held.1 != storage_key);
        self.order.retain(|held| held.1 != storage_key);
    }

    /// How many answers are held, checking that the eviction order names
    /// each of them once.
    #[cfg(test)]
    fn held_answers(&self) -> usize {
        assert_eq!(self.order.len(), self.entries.len());
        assert!(self.order.iter().all(|key| self.entries.contains_key(key)));
        self.entries.len()
    }

    fn issue_ticket(&mut self) -> u64 {
        self.issued += 1;
        self.issued
    }

    /// The cached location, if a record was seen. Absence is never answered
    /// from here: a log can be opened before its session's record is
    /// created, and the record's layout must win once it exists. A session
    /// with no answer here is taken for legacy until its stream is missing.
    fn answer(&self, key: &CacheKey) -> Option<LogLocation> {
        self.entries.get(key)?.location.clone()
    }

    /// See [`known_cohort`].
    fn known_cohort(&self, key: &CacheKey) -> Option<KnownCohort> {
        let held = self.entries.get(key)?;
        match held.location {
            Some(LogLocation::Cohort(_)) => Some(KnownCohort::Located),
            _ => held.after_cohort.then_some(KnownCohort::Deleted),
        }
    }

    /// Keep `observed` if it saw a later state than the answer held for its
    /// key. Absent answers are kept too, so a slower read of the record they
    /// replaced can't bring it back, and an absent answer that replaces a
    /// cohort one carries that forward in `after_cohort`. An answer with a
    /// record replaces the entry, which clears it.
    ///
    /// A cohort answer that loses to an absent one still sets the absent
    /// one's `after_cohort`: the read's caller acts on the location it saw,
    /// and when it finds the prefix purged and reads the record again, the
    /// session must not pass for legacy.
    fn remember(&mut self, key: CacheKey, mut observed: Observation) {
        let held = self.entries.get_mut(&key);
        let newer = match &held {
            Some(held) => observed.supersedes(held),
            None => observed.ticket > self.evicted_up_to,
        };
        if !newer {
            if let Some(held) = held.filter(|held| held.location.is_none()) {
                held.after_cohort |= matches!(observed.location, Some(LogLocation::Cohort(_)));
            }
            return;
        }
        observed.after_cohort =
            observed.location.is_none() && held.as_deref().is_some_and(was_cohort);
        if let Some(held) = held {
            *held = observed;
            return;
        }
        let key: Arc<CacheKey> = key.into();
        self.order.push_back(key.clone());
        self.entries.insert(key, observed);
        if self.entries.len() > self.capacity {
            let evicted = self
                .order
                .pop_front()
                .and_then(|oldest| self.entries.remove(&oldest));
            if let Some(evicted) = evicted {
                self.evicted_up_to = self.evicted_up_to.max(evicted.ticket);
            }
        }
    }
}

/// Whether `held` names a cohort location, or is an absent answer that
/// followed one.
fn was_cohort(held: &Observation) -> bool {
    held.after_cohort || matches!(held.location, Some(LogLocation::Cohort(_)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUCKET: i128 = 1;

    /// `storage_key` as read from server `server_id`.
    fn on(server_id: &str, storage_key: &str) -> CacheKey {
        (ServerId(server_id.into()), storage_key.into())
    }

    /// `storage_key` as read from the one server most tests use.
    fn key(storage_key: &str) -> CacheKey {
        on("a", storage_key)
    }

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
            after_cohort: false,
        }
    }

    fn legacy_record(ticket: u64, revision: u64) -> Observation {
        Observation {
            location: Some(LogLocation::Legacy),
            ..deleted(ticket, revision)
        }
    }

    fn deleted(ticket: u64, revision: u64) -> Observation {
        Observation {
            ticket,
            message: version(BUCKET, revision),
            location: None,
            after_cohort: false,
        }
    }

    fn no_message(ticket: u64) -> Observation {
        Observation {
            ticket,
            message: None,
            location: None,
            after_cohort: false,
        }
    }

    #[test]
    fn an_earlier_read_stored_last_does_not_replace_a_re_created_record() {
        // The first read saw A; the session was deleted and created again,
        // and a later read saw B and was stored first.
        let mut cache = LocationCache::new(4);
        cache.remember(key("k"), record(2, 8, "b"));
        cache.remember(key("k"), record(1, 5, "a"));
        assert_eq!(cache.answer(&key("k")), Some(location("b")));
    }

    #[test]
    fn a_read_that_saw_no_message_blocks_an_earlier_read_of_the_record() {
        // The record's deletion marker had expired by the time the later
        // read was answered.
        let mut cache = LocationCache::new(4);
        cache.remember(key("k"), no_message(2));
        cache.remember(key("k"), record(1, 5, "a"));
        assert_eq!(cache.answer(&key("k")), None);

        // The same with the bucket gone, after the record was cached.
        let mut cache = LocationCache::new(4);
        cache.remember(key("k"), record(1, 5, "a"));
        cache.remember(key("k"), no_message(2));
        assert_eq!(cache.answer(&key("k")), None);
    }

    #[test]
    fn a_later_revision_wins_over_a_later_ticket() {
        // The read issued first was answered after the record changed; the
        // read issued second was answered before.
        let mut cache = LocationCache::new(4);
        cache.remember(key("k"), record(2, 5, "a"));
        cache.remember(key("k"), record(1, 8, "b"));
        assert_eq!(cache.answer(&key("k")), Some(location("b")));

        // A deletion marker is a revision too.
        cache.remember(key("k"), deleted(3, 9));
        cache.remember(key("k"), record(4, 8, "b"));
        assert_eq!(cache.answer(&key("k")), None);
    }

    #[test]
    fn a_re_created_bucket_is_ordered_by_ticket() {
        // Revisions restart in a new bucket, so B's lower revision is not
        // older than A's.
        let mut cache = LocationCache::new(4);
        cache.remember(key("k"), record(1, 500, "a"));
        cache.remember(
            key("k"),
            Observation {
                ticket: 2,
                message: version(BUCKET + 1, 3),
                location: Some(location("b")),
                after_cohort: false,
            },
        );
        assert_eq!(cache.answer(&key("k")), Some(location("b")));
    }

    #[test]
    fn the_oldest_key_is_evicted_when_full() {
        let mut cache = LocationCache::new(2);
        cache.remember(key("a"), record(1, 1, "a"));
        cache.remember(key("b"), record(2, 2, "b"));
        cache.remember(key("a"), record(3, 3, "a2"));
        cache.remember(key("c"), record(4, 4, "c"));
        assert_eq!(cache.answer(&key("a")), None);
        assert!(cache.answer(&key("b")).is_some() && cache.answer(&key("c")).is_some());
        assert_eq!(cache.held_answers(), 2);
    }

    /// A key dropped from the middle frees its place: the next insert
    /// evicts nothing, later ones evict in first-insert order, and the
    /// dropped key, inserted again, is the newest.
    #[test]
    fn a_key_removed_from_the_middle_leaves_the_eviction_order() {
        let mut cache = LocationCache::new(3);
        for (ticket, name) in [(1, "a"), (2, "b"), (3, "c")] {
            cache.remember(key(name), record(ticket, ticket, name));
        }
        cache.forget("b");
        cache.remember(key("d"), record(4, 4, "d"));
        assert_eq!(cache.held_answers(), 3);
        assert!(["a", "c", "d"]
            .iter()
            .all(|name| cache.answer(&key(name)).is_some()));

        cache.remember(key("e"), record(5, 5, "e"));
        assert_eq!(cache.answer(&key("a")), None);
        cache.remember(key("b"), record(6, 6, "b"));
        assert_eq!(cache.answer(&key("c")), None);
        cache.remember(key("f"), record(7, 7, "f"));
        assert_eq!(cache.answer(&key("d")), None);
        assert!(["e", "b", "f"]
            .iter()
            .all(|name| cache.answer(&key(name)).is_some()));
        assert_eq!(cache.held_answers(), 3);
    }

    /// Keys removed and inserted again, over and over, never leave the
    /// cache holding more than its capacity or forgetting a live key early.
    #[test]
    fn insert_and_remove_cycles_stay_within_capacity() {
        let mut cache = LocationCache::new(4);
        for ticket in 1..=2_000u64 {
            let name = format!("k{}", ticket % 7);
            cache.remember(key(&name), record(ticket, ticket, &name));
            if ticket % 3 == 0 {
                cache.forget(&format!("k{}", (ticket + 1) % 7));
            }
            assert!(
                cache.held_answers() <= 4,
                "{} answers held",
                cache.held_answers()
            );
            assert!(cache.answer(&key(&name)).is_some(), "{name} was dropped");
        }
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

    #[tokio::test]
    async fn a_read_is_repeated_after_a_bucket_open_the_cluster_could_not_answer() {
        let attempts = std::cell::Cell::new(0);
        let answer = while_bucket_unavailable(|| {
            attempts.set(attempts.get() + 1);
            let first = attempts.get() == 1;
            async move {
                if first {
                    let unavailable = bucket_error(server(ErrorCode::CLUSTER_NOT_AVAILABLE));
                    return Err(anyhow::Error::new(unavailable).context("open the bucket"));
                }
                Ok(RecordState::Never)
            }
        })
        .await
        .unwrap();
        assert_eq!(answer, RecordState::Never);
        assert_eq!(attempts.get(), 2);
    }

    #[tokio::test]
    async fn a_read_that_fails_another_way_is_not_repeated() {
        let attempts = std::cell::Cell::new(0);
        let error = while_bucket_unavailable(|| {
            attempts.set(attempts.get() + 1);
            async {
                let invalid = bucket_error(GetStreamErrorKind::InvalidStreamName);
                Err::<RecordState, _>(anyhow::Error::new(invalid).context("open the bucket"))
            }
        })
        .await
        .unwrap_err();
        assert_eq!(attempts.get(), 1);
        assert!(error.downcast_ref::<KeyValueError>().is_some(), "{error:#}");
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
        cache.remember(key("a"), record(2, 8, "b"));
        cache.remember(key("x"), record(3, 1, "x"));
        assert_eq!(cache.answer(&key("a")), None);

        // Started before the evicted answer was read.
        cache.remember(key("a"), record(1, 5, "a"));
        assert_eq!(cache.answer(&key("a")), None);

        cache.remember(key("a"), record(4, 8, "b"));
        assert_eq!(cache.answer(&key("a")), Some(location("b")));
    }

    #[test]
    fn an_absent_answer_after_a_cohort_one_remembers_the_session_was_cohort() {
        let mut cache = LocationCache::new(4);
        cache.remember(key("k"), record(1, 5, "a"));
        assert_eq!(Some(KnownCohort::Located), cache.known_cohort(&key("k")));
        cache.remember(key("k"), deleted(2, 6));
        assert_eq!(Some(KnownCohort::Deleted), cache.known_cohort(&key("k")));
        // Absence is still not an answer.
        assert_eq!(cache.answer(&key("k")), None);

        // The same when the deletion marker had expired, or the bucket was
        // gone, by the time the later read was answered.
        let mut cache = LocationCache::new(4);
        cache.remember(key("k"), record(1, 5, "a"));
        cache.remember(key("k"), no_message(2));
        assert_eq!(Some(KnownCohort::Deleted), cache.known_cohort(&key("k")));
    }

    #[test]
    fn it_stays_remembered_across_later_absent_reads() {
        let mut cache = LocationCache::new(4);
        cache.remember(key("k"), record(1, 5, "a"));
        cache.remember(key("k"), deleted(2, 6));
        cache.remember(key("k"), no_message(3));
        cache.remember(key("k"), deleted(4, 7));
        assert_eq!(Some(KnownCohort::Deleted), cache.known_cohort(&key("k")));
    }

    #[test]
    fn a_later_record_forgets_it() {
        let mut cache = LocationCache::new(4);
        cache.remember(key("k"), record(1, 5, "a"));
        cache.remember(key("k"), deleted(2, 6));
        cache.remember(key("k"), legacy_record(3, 7));
        assert_eq!(None, cache.known_cohort(&key("k")));
        // Deleted again, this time as the legacy session it became.
        cache.remember(key("k"), deleted(4, 8));
        assert_eq!(None, cache.known_cohort(&key("k")));

        let mut cache = LocationCache::new(4);
        cache.remember(key("k"), record(1, 5, "a"));
        cache.remember(key("k"), deleted(2, 6));
        cache.remember(key("k"), record(3, 7, "b"));
        // The deletion is forgotten; the session is a cohort one again.
        assert_eq!(Some(KnownCohort::Located), cache.known_cohort(&key("k")));
        assert_eq!(cache.answer(&key("k")), Some(location("b")));
    }

    #[test]
    fn a_cached_cohort_location_makes_a_legacy_answer_stale() {
        // A caller's read saw the deleted session's record gone and answered
        // legacy; before it acts on that, another read in the process sees
        // the session created again as a cohort one.
        let mut cache = LocationCache::new(4);
        cache.remember(key("k"), record(1, 5, "a"));
        cache.remember(key("k"), deleted(2, 6));
        cache.remember(key("k"), record(3, 7, "b"));
        assert_eq!(Some(KnownCohort::Located), cache.known_cohort(&key("k")));

        // The same when the read of the new record finished first, so the
        // caller's absent answer was never kept.
        let mut cache = LocationCache::new(4);
        cache.remember(key("k"), record(1, 5, "a"));
        cache.remember(key("k"), record(3, 7, "b"));
        cache.remember(key("k"), deleted(2, 6));
        assert_eq!(Some(KnownCohort::Located), cache.known_cohort(&key("k")));
        assert_eq!(cache.answer(&key("k")), Some(location("b")));
    }

    #[test]
    fn an_absent_answer_for_a_session_never_seen_as_cohort_is_just_legacy() {
        let mut cache = LocationCache::new(4);
        cache.remember(key("k"), deleted(1, 6));
        assert_eq!(None, cache.known_cohort(&key("k")));
        cache.remember(key("l"), legacy_record(2, 3));
        cache.remember(key("l"), deleted(3, 4));
        assert_eq!(None, cache.known_cohort(&key("l")));
        assert_eq!(None, cache.known_cohort(&key("never read")));

        // A legacy record that loses to the absent answer leaves it as it is.
        let mut cache = LocationCache::new(4);
        cache.remember(key("l"), deleted(2, 6));
        cache.remember(key("l"), legacy_record(1, 5));
        assert_eq!(None, cache.known_cohort(&key("l")));
    }

    #[test]
    fn a_cohort_read_that_loses_to_an_absent_answer_still_counts() {
        // The read that saw the record was answered before the deletion and
        // stored after it. Its caller acts on the cohort location, finds the
        // prefix purged and reads the record again: that read must not take
        // the session for legacy.
        let mut cache = LocationCache::new(4);
        cache.remember(key("k"), deleted(2, 6));
        cache.remember(key("k"), record(1, 5, "a"));
        assert_eq!(Some(KnownCohort::Deleted), cache.known_cohort(&key("k")));
        // The absent answer is still the one held.
        assert_eq!(cache.answer(&key("k")), None);
        cache.remember(key("k"), no_message(3));
        assert_eq!(Some(KnownCohort::Deleted), cache.known_cohort(&key("k")));

        // The same when the bucket was gone by the time the later read was
        // answered.
        let mut cache = LocationCache::new(4);
        cache.remember(key("k"), no_message(2));
        cache.remember(key("k"), record(1, 5, "a"));
        assert_eq!(Some(KnownCohort::Deleted), cache.known_cohort(&key("k")));
    }

    #[test]
    fn a_deletion_marker_reads_as_deleted_and_no_message_as_never() {
        assert_eq!(deleted(1, 6).state(), RecordState::Deleted);
        assert_eq!(no_message(1).state(), RecordState::Never);
        assert_eq!(
            legacy_record(1, 5).state(),
            RecordState::Live(LogLocation::Legacy)
        );
        assert_eq!(record(1, 5, "a").state(), RecordState::Live(location("a")));
    }

    #[test]
    fn answers_for_one_key_on_two_servers_are_kept_apart() {
        // The same storage key on two clusters names two sessions.
        let mut cache = LocationCache::new(4);
        cache.remember(on("a", "k"), record(1, 5, "a"));
        assert_eq!(cache.answer(&on("b", "k")), None);
        assert_eq!(None, cache.known_cohort(&on("b", "k")));

        cache.remember(on("b", "k"), legacy_record(2, 3));
        cache.remember(on("a", "k"), deleted(3, 6));
        assert_eq!(
            Some(KnownCohort::Deleted),
            cache.known_cohort(&on("a", "k"))
        );
        assert_eq!(None, cache.known_cohort(&on("b", "k")));
        assert_eq!(cache.answer(&on("b", "k")), Some(LogLocation::Legacy));
    }

    #[test]
    fn an_empty_server_id_names_no_server() {
        assert_eq!(ServerId::known(String::new()), None);
        assert_eq!(ServerId::known("a".into()), Some(ServerId("a".into())));
    }

    /// Before its first connect completes a client reports an empty server
    /// id. It neither answers from the cache, even from an entry stored
    /// under that empty id, nor is taken for any server's client.
    #[tokio::test]
    async fn a_client_not_yet_connected_does_not_use_the_cache() {
        let client = async_nats::ConnectOptions::new()
            .retry_on_initial_connect()
            .connect("nats://127.0.0.1:1")
            .await
            .unwrap();
        let unconnected = jetstream::new(client);
        let storage_key = uuid::Uuid::new_v4().to_string();
        assert_eq!(cache_key(&unconnected, &storage_key), None);

        {
            let mut cache = lock_cache();
            let ticket = cache.issue_ticket();
            cache.remember(
                (ServerId(String::new()), storage_key.clone()),
                record(ticket, 5, "a"),
            );
        }
        assert_eq!(
            resolve(&unconnected, &storage_key, Freshness::Cached)
                .await
                .unwrap(),
            LogLocation::Legacy
        );
        assert_eq!(known_cohort(&unconnected, &storage_key), None);
        forget(&storage_key);
    }

    #[test]
    fn an_evicted_session_is_forgotten() {
        let mut cache = LocationCache::new(1);
        cache.remember(key("k"), record(1, 5, "a"));
        cache.remember(key("k"), deleted(2, 6));
        assert_eq!(Some(KnownCohort::Deleted), cache.known_cohort(&key("k")));
        cache.remember(key("x"), record(3, 7, "x"));
        assert_eq!(None, cache.known_cohort(&key("k")));
        cache.remember(key("k"), deleted(4, 8));
        assert_eq!(None, cache.known_cohort(&key("k")));
    }
}
