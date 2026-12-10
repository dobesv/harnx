//! Purge session logs in `SESSIONS_` cohort streams that no session record
//! names, once nothing has written to them for the retention window, then
//! delete the cohort streams left old and empty.
//!
//! A cohort stream holds many sessions' logs, each under its own prefix, so
//! the sweep purges prefixes, and deletes a stream only once it holds none:
//! see [`old_enough`] and [`streams_named_by_records`]. A prefix with entries
//! is an orphan when its storage key has no live record, or when the live
//! record names another location because the session was created again
//! ([`crate::cohort_stream_orphans`]). It is idle once the tail entry, the
//! newest one under the prefix, is older than the window.
//!
//! A superseded prefix is purged alone: its storage key belongs to the live
//! session, whose leases and A2A state say nothing about the old prefix. A
//! prefix whose key has no record is what is left of a whole session, so it
//! is kept while a lease or an unresolved A2A task holds the key or while any
//! other log of the key is recent; otherwise the session cascade runs and
//! then every prefix of the key this pass listed is purged. The cascade goes
//! first, so one that fails part way leaves the prefixes, and with them the
//! key, for the next pass to find.
//!
//! Only streams whose name parses, whose subjects are exactly a cohort's and
//! whose limits, retention, rollup and message TTL settings are the ones a
//! cohort stream is created with are listed, and only prefixes the listing
//! parsed are purged, so nothing is purged that could hold a subject outside
//! one session's log. Every guard is read again from live state, the record
//! from the stream leader, just before the purge.

use crate::cohort_stream_orphans::{prefix_owner, storage_key_of, PrefixOwner};
use crate::nats_admin;
use crate::nats_session_log::{prefix_tail, purge_cohort_log, stream_name_for_session};
use crate::session_log_layout::{CohortLocation, CohortStream};
use crate::session_stream_gc::{
    last_write_unix_secs, validate_cleanup_options, OrphanStreamCleanupOptions,
    OrphanStreamCleanupWindow, StreamGcContext,
};
use anyhow::Result;
use async_nats::jetstream::stream::Info as StreamInfo;
use listing::{idle_orphans, list_prefixes, prefixes_by_key};
use removal::remove_empty_streams;
pub(crate) use removal::{old_enough, streams_named_by_records};
use std::collections::{HashMap, HashSet};

mod listing;
mod removal;

/// Per-pass counters.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CohortCleanupStats {
    /// `SESSIONS_` streams the stream listing returned, mapped or not.
    pub streams: usize,
    /// Prefixes with entries in the streams whose prefixes were listed.
    pub prefixes: usize,
    /// Orphan prefixes past the window: the candidates. Those the batch
    /// limit left for a later pass are counted in `deferred`, and those an
    /// incomplete listing kept in `kept_unlisted`.
    pub idle_orphans: usize,
    /// Prefixes purged, the siblings purged with a session's cascade
    /// included.
    pub purged: usize,
    pub entries_purged: u64,
    /// Storage keys with no record whose session cascade ran.
    pub sessions_deleted: usize,
    /// Held by a session lease, a scoped A2A lease or an unresolved A2A task.
    pub skipped_active: usize,
    /// Named by a record, or by one whose location can't be read, by the
    /// time of the purge.
    pub skipped_metadata: usize,
    /// Written to between the listing and the purge, or another log of the
    /// key was.
    pub skipped_recent: usize,
    /// Left for a later pass by the batch limit.
    pub deferred: usize,
    /// Kept because the key has no record and a stream's prefixes could
    /// not all be listed this pass, so another log of the key may be recent.
    /// They wait until every stream can be listed.
    pub kept_unlisted: usize,
    /// Cohort streams whose subjects or settings are not a cohort's,
    /// subjects that are not a prefix's first entry, and streams that hold
    /// messages but no prefix's first entry. Reported and never purged.
    pub unmapped: usize,
    /// Cohort streams deleted once old, empty and named by no record.
    pub streams_deleted: usize,
    pub errors: usize,
}

impl CohortCleanupStats {
    /// Idle orphan prefixes the pass found and deliberately kept.
    pub fn kept(&self) -> usize {
        self.skipped_active
            + self.skipped_metadata
            + self.skipped_recent
            + self.deferred
            + self.kept_unlisted
    }
}

/// What a guarded purge of one prefix did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardedPrefixPurge {
    /// The prefix holds no entries; nothing was done.
    AlreadyGone,
    /// A record names the prefix, or names a location that can't be read.
    Named,
    /// A session or A2A lease, or an unresolved A2A task, holds the key.
    Active,
    /// The prefix, or another log of the key, was written within the window.
    Recent,
    /// The key has no record, and a stream's prefixes could not all be
    /// listed this pass, so another of its logs may be recent: kept for a
    /// later pass.
    ListingIncomplete,
    /// The prefix was purged, and with `session_deleted` the key's session
    /// cascade ran and every prefix of the key was purged.
    Purged { entries: u64, session_deleted: bool },
}

/// The other prefixes of a storage key that a pass listed, in any cohort
/// stream.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Siblings<'a> {
    /// Every mapped stream's prefixes were listed, so these are all of them.
    Listed(&'a [CohortLocation]),
    /// A stream's prefixes could not be listed, were left out because it is
    /// not read as a cohort stream, or include entries under no listed
    /// prefix: the key may have logs the pass did not see.
    Unknown,
}

/// Purge idle orphan prefixes from `streams`, the `SESSIONS_` streams a
/// listing of the cluster returned, at most `max_deletions` of them, counted
/// separately from the `SESSION_` sweep's. Every failure is counted in the
/// stats, invalid options included, and the pass goes on where it can.
///
/// `now_unix_secs` is injectable so tests can age a prefix past the window
/// without waiting out the clock.
pub(crate) async fn cohort_cleanup_pass(
    ctx: &StreamGcContext,
    streams: &[StreamInfo],
    now_unix_secs: u64,
    options: &OrphanStreamCleanupOptions,
) -> CohortCleanupStats {
    let mut stats = CohortCleanupStats::default();
    if let Err(error) = validate_cleanup_options(options) {
        log::warn!("cohort session log cleanup did not run: {error:#}");
        stats.errors += 1;
        return stats;
    }
    let window = OrphanStreamCleanupWindow {
        now_unix_secs,
        idle_secs: options.idle_secs,
    };
    // List every stream's prefixes before purging anything: a key's prefixes
    // can sit in several streams, and the guards on one need all of them.
    let listed = list_prefixes(ctx, streams, &mut stats).await;
    stats.prefixes = listed.prefixes.len();
    let idle = idle_orphans(ctx, &listed.prefixes, window.cutoff(), &mut stats).await;
    stats.idle_orphans = idle.len();
    if listed.incomplete {
        log::warn!(
            "cohort session log cleanup keeps every prefix whose key has no record this pass: \
             a stream's prefixes were not all listed, so another log of the key may be recent"
        );
    }
    let mut sweep = Sweep {
        ctx,
        by_key: prefixes_by_key(&listed.prefixes),
        listing_incomplete: listed.incomplete,
        window,
        max_deletions: options.max_deletions,
        purged: HashSet::new(),
    };
    sweep.purge_all(&idle, &mut stats).await;
    // After the purges, so a stream this pass emptied goes in the same pass.
    let old: Vec<&CohortStream> = listed
        .streams
        .iter()
        .filter(|stream| old_enough(stream, now_unix_secs))
        .collect();
    remove_empty_streams(ctx, &old, options.max_deletions, &mut stats).await;
    stats
}

/// Apply every guard to one orphan prefix, reading each from live state,
/// and purge it only if they all pass.
pub(crate) async fn purge_orphan_prefix_guarded(
    ctx: &StreamGcContext,
    location: &CohortLocation,
    siblings: Siblings<'_>,
    window: OrphanStreamCleanupWindow,
) -> Result<GuardedPrefixPurge> {
    let owner = prefix_owner(ctx, location).await?;
    if matches!(owner, PrefixOwner::Named | PrefixOwner::Unreadable) {
        return Ok(GuardedPrefixPurge::Named);
    }
    let Some(tail) = prefix_tail(&ctx.jetstream, location).await? else {
        return Ok(GuardedPrefixPurge::AlreadyGone);
    };
    if tail.last_write_unix_secs >= window.cutoff() {
        return Ok(GuardedPrefixPurge::Recent);
    }
    if owner == PrefixOwner::Superseded {
        let entries = purge_cohort_log(&ctx.jetstream, location).await?;
        return Ok(GuardedPrefixPurge::Purged {
            entries,
            session_deleted: false,
        });
    }
    let Siblings::Listed(siblings) = siblings else {
        return Ok(GuardedPrefixPurge::ListingIncomplete);
    };
    purge_orphan_session(ctx, location, siblings, window.cutoff()).await
}

/// Rule for a key with no record: the prefix is what is left of a whole
/// session.
///
/// The guards are read slowest first, so that the ones a session taken up
/// again changes soonest are the freshest at the cascade: whether another
/// log of the key is recent (its own `SESSION_` stream, then one tail per
/// sibling, a threshold of days), then whether a lease or an unresolved A2A
/// task holds the key, then the record, which the cascade's entry reads
/// from the leader itself.
async fn purge_orphan_session(
    ctx: &StreamGcContext,
    location: &CohortLocation,
    siblings: &[CohortLocation],
    cutoff: u64,
) -> Result<GuardedPrefixPurge> {
    let storage_key = storage_key_of(location)?;
    if another_log_is_recent(ctx, storage_key, siblings, cutoff).await? {
        return Ok(GuardedPrefixPurge::Recent);
    }
    if ctx.is_active(storage_key).await? {
        return Ok(GuardedPrefixPurge::Active);
    }
    // The record was read first, several requests ago. A session created
    // for the key since then is found by the cascade's own read, which
    // leaves it, its new log included.
    // Boxed: the cascade's future is large, and the sweep's own frames sit
    // above it on a worker thread's stack.
    let deleted = Box::pin(nats_admin::delete_orphan_session_state(
        &ctx.jetstream,
        ctx.lease_store.clone(),
        storage_key,
    ))
    .await?;
    if deleted.is_none() {
        return Ok(GuardedPrefixPurge::Named);
    }
    let mut entries = 0;
    for prefix in std::iter::once(location).chain(siblings) {
        entries += purge_cohort_log(&ctx.jetstream, prefix).await?;
    }
    Ok(GuardedPrefixPurge::Purged {
        entries,
        session_deleted: true,
    })
}

/// Whether the key's own `SESSION_` stream, or another of its prefixes, was
/// written at or after `cutoff`.
async fn another_log_is_recent(
    ctx: &StreamGcContext,
    storage_key: &str,
    siblings: &[CohortLocation],
    cutoff: u64,
) -> Result<bool> {
    let own = ctx
        .fresh_stream_info(&stream_name_for_session(storage_key))
        .await?;
    if own.is_some_and(|info| last_write_unix_secs(&info) >= cutoff) {
        return Ok(true);
    }
    for sibling in siblings {
        let tail = prefix_tail(&ctx.jetstream, sibling).await?;
        if tail.is_some_and(|tail| tail.last_write_unix_secs >= cutoff) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The purge half of one pass.
struct Sweep<'a> {
    ctx: &'a StreamGcContext,
    by_key: HashMap<String, Vec<CohortLocation>>,
    /// A stream's prefixes were not all listed: `by_key` may miss some.
    listing_incomplete: bool,
    window: OrphanStreamCleanupWindow,
    max_deletions: usize,
    /// Prefixes purged so far, siblings included, which later candidates
    /// skip.
    purged: HashSet<String>,
}

impl Sweep<'_> {
    /// Purge `idle` in order until the batch limit. The limit is checked
    /// before each candidate, so a key's prefixes are purged together even
    /// when that takes the count past it.
    async fn purge_all(&mut self, idle: &[CohortLocation], stats: &mut CohortCleanupStats) {
        for (index, location) in idle.iter().enumerate() {
            if self.purged.contains(&location.prefix) {
                continue;
            }
            if stats.purged >= self.max_deletions {
                let left = idle[index..]
                    .iter()
                    .filter(|left| !self.purged.contains(&left.prefix))
                    .count();
                stats.deferred += left;
                log::info!(
                    "cohort session log cleanup reached the batch limit of {}; {left} idle \
                     orphan prefixes wait for the next pass",
                    self.max_deletions,
                );
                break;
            }
            let siblings = self.siblings_of(location);
            let listed = if self.listing_incomplete {
                Siblings::Unknown
            } else {
                Siblings::Listed(&siblings)
            };
            let result = purge_orphan_prefix_guarded(self.ctx, location, listed, self.window).await;
            self.record(stats, location, &siblings, result);
        }
    }

    /// The other prefixes of `location`'s storage key that the pass listed.
    fn siblings_of(&self, location: &CohortLocation) -> Vec<CohortLocation> {
        location
            .storage_key()
            .and_then(|key| self.by_key.get(key))
            .into_iter()
            .flatten()
            .filter(|other| other.prefix != location.prefix)
            .cloned()
            .collect()
    }

    fn record(
        &mut self,
        stats: &mut CohortCleanupStats,
        location: &CohortLocation,
        siblings: &[CohortLocation],
        result: Result<GuardedPrefixPurge>,
    ) {
        match result {
            Ok(GuardedPrefixPurge::Purged {
                entries,
                session_deleted,
            }) => {
                let siblings: &[CohortLocation] = if session_deleted { siblings } else { &[] };
                // A candidate is never one this pass purged already, but a
                // sibling an earlier purge of this pass took is not counted
                // twice.
                self.purged.insert(location.prefix.clone());
                let siblings_purged = siblings
                    .iter()
                    .filter(|purged| self.purged.insert(purged.prefix.clone()))
                    .count();
                log::info!(
                    "purged idle orphan session log: stream={} prefix={} entries={entries} \
                     session_deleted={session_deleted} siblings_purged={siblings_purged}",
                    location.stream,
                    location.prefix,
                );
                stats.purged += 1 + siblings_purged;
                stats.entries_purged += entries;
                stats.sessions_deleted += usize::from(session_deleted);
            }
            Ok(GuardedPrefixPurge::Named) => stats.skipped_metadata += 1,
            Ok(GuardedPrefixPurge::Active) => stats.skipped_active += 1,
            Ok(GuardedPrefixPurge::Recent) => stats.skipped_recent += 1,
            Ok(GuardedPrefixPurge::ListingIncomplete) => stats.kept_unlisted += 1,
            Ok(GuardedPrefixPurge::AlreadyGone) => {}
            Err(error) => {
                log::warn!(
                    "orphan session log purge failed: stream={} prefix={} err={error:#}",
                    location.stream,
                    location.prefix
                );
                stats.errors += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod record_race_tests;

#[cfg(test)]
mod leaderless_tests;

#[cfg(test)]
mod one_listing_tests;
