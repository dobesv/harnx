//! The listing half of a cohort sweep: every prefix with entries in the
//! cohort streams that map, and which of them are idle orphans.

use super::CohortCleanupStats;
use crate::cohort_stream_orphans::{
    holds_unlisted_messages, mapped_stream, prefix_owner, PrefixOwner, Unmapped,
};
use crate::nats_session_log::{list_cohort_prefixes, prefix_tail};
use crate::session_log_layout::{CohortLocation, CohortStream};
use crate::session_stream_gc::StreamGcContext;
use anyhow::Result;
use async_nats::jetstream::stream::Info as StreamInfo;
use std::collections::HashMap;

/// What one pass listed.
#[derive(Default)]
pub(super) struct Listed {
    /// Every cohort stream that maps and whose prefixes were listed.
    pub streams: Vec<CohortStream>,
    /// Every prefix with entries in them.
    pub prefixes: Vec<CohortLocation>,
    /// Whether a mapped stream's prefixes could not be listed, a mapped
    /// stream holds messages under no prefix's entry 1 or a first-entry
    /// subject that is no minted prefix's, or a stream that could hold
    /// session logs was left out for its name, subjects or settings, so a
    /// storage key may have logs the pass did not see.
    pub incomplete: bool,
}

/// Every stream of `streams` that maps and every prefix with entries in
/// them, counting the streams and what could not be listed. A stream whose
/// prefixes can't be listed, or that is not read as a cohort stream while
/// its subjects could hold session logs, is left out, neither swept nor
/// removed, and marks the listing incomplete. A stream that lists no session
/// log but still holds messages marks it incomplete too, and so does one
/// that lists a first-entry subject of no minted prefix.
pub(super) async fn list_prefixes(
    ctx: &StreamGcContext,
    streams: &[StreamInfo],
    stats: &mut CohortCleanupStats,
) -> Listed {
    stats.streams = streams.len();
    let mut listed = Listed::default();
    for info in streams {
        list_stream(ctx, info, stats, &mut listed).await;
    }
    listed
}

async fn list_stream(
    ctx: &StreamGcContext,
    info: &StreamInfo,
    stats: &mut CohortCleanupStats,
    listed: &mut Listed,
) {
    let stream = match mapped_stream(&info.config) {
        Ok(stream) => stream,
        Err(unmapped) => {
            leave_unmapped(info, &unmapped, stats, listed);
            return;
        }
    };
    let prefixes = match list_cohort_prefixes(&ctx.jetstream, &stream).await {
        Ok(prefixes) => prefixes,
        Err(error) => {
            log::warn!(
                "cohort session log cleanup skipped a stream whose prefixes could not be \
                 listed; it is neither swept nor removed this pass: stream={} err={error:#}",
                info.config.name
            );
            stats.errors += 1;
            listed.incomplete = true;
            return;
        }
    };
    if prefixes.locations.is_empty() && prefixes.unparsed.is_empty() {
        check_unlisted_messages(ctx, info, stats, listed).await;
    }
    listed.streams.push(stream);
    if let Some(first) = prefixes.unparsed.first() {
        // Such a subject is under a prefix `mint` does not give, which the
        // pass can't tell from a log of a key whose other prefix is idle.
        log::warn!(
            "cohort stream holds subjects that are not a session log's first entry; leaving \
             them for manual review, and keeping every prefix whose key has no record this \
             pass: stream={} subjects={} first={first}",
            info.config.name,
            prefixes.unparsed.len()
        );
        stats.unmapped += prefixes.unparsed.len();
        listed.incomplete = true;
    }
    listed.prefixes.extend(prefixes.locations);
}

/// Count a `SESSIONS_` stream that is not read as a cohort stream, which is
/// never listed or touched. One that could still hold session logs, of any
/// key, marks the listing incomplete.
fn leave_unmapped(
    info: &StreamInfo,
    unmapped: &Unmapped,
    stats: &mut CohortCleanupStats,
    listed: &mut Listed,
) {
    stats.unmapped += 1;
    if unmapped.may_hold_session_logs() {
        log::warn!(
            "SESSIONS_ stream can't be read as a cohort stream and may hold session logs; \
             leaving it for manual review, and its prefixes are not listed this pass: \
             stream={} reason={}",
            info.config.name,
            unmapped.reason()
        );
        listed.incomplete = true;
    } else {
        log::warn!(
            "SESSIONS_ stream is not a cohort stream; leaving it for manual review: \
             stream={} reason={}",
            info.config.name,
            unmapped.reason()
        );
    }
}

/// Count a mapped stream that lists no session log but still holds messages
/// as unmapped. Those entries are under no entry 1, so they could be the
/// recent log of a key with no record whose other prefix is idle: the
/// listing is incomplete, as it is when a stream can't be listed.
async fn check_unlisted_messages(
    ctx: &StreamGcContext,
    info: &StreamInfo,
    stats: &mut CohortCleanupStats,
    listed: &mut Listed,
) {
    match holds_unlisted_messages(ctx, info).await {
        Ok(false) => {}
        Ok(true) => {
            log::warn!(
                "cohort stream holds messages but no session log's first entry; leaving them \
                 for manual review, and keeping every prefix whose key has no record this \
                 pass: stream={}",
                info.config.name
            );
            stats.unmapped += 1;
            listed.incomplete = true;
        }
        Err(error) => {
            log::warn!(
                "cohort session log cleanup could not read again a stream that lists no \
                 session log; keeping every prefix whose key has no record this pass: \
                 stream={} err={error:#}",
                info.config.name
            );
            stats.errors += 1;
            listed.incomplete = true;
        }
    }
}

/// The orphan prefixes of `listed` last written before `cutoff`. A prefix
/// whose record or tail can't be read is counted as an error and skipped.
pub(super) async fn idle_orphans(
    ctx: &StreamGcContext,
    listed: &[CohortLocation],
    cutoff: u64,
    stats: &mut CohortCleanupStats,
) -> Vec<CohortLocation> {
    let mut idle = Vec::new();
    for location in listed {
        match is_idle_orphan(ctx, location, cutoff).await {
            Ok(true) => idle.push(location.clone()),
            Ok(false) => {}
            Err(error) => {
                log::warn!(
                    "cohort session log cleanup could not judge a prefix: stream={} prefix={} \
                     err={error:#}",
                    location.stream,
                    location.prefix
                );
                stats.errors += 1;
            }
        }
    }
    idle
}

async fn is_idle_orphan(
    ctx: &StreamGcContext,
    location: &CohortLocation,
    cutoff: u64,
) -> Result<bool> {
    let owner = prefix_owner(ctx, location).await?;
    if !matches!(owner, PrefixOwner::NoRecord | PrefixOwner::Superseded) {
        return Ok(false);
    }
    let tail = prefix_tail(&ctx.jetstream, location).await?;
    Ok(tail.is_some_and(|tail| tail.last_write_unix_secs < cutoff))
}

/// `listed` grouped by storage key.
pub(super) fn prefixes_by_key(listed: &[CohortLocation]) -> HashMap<String, Vec<CohortLocation>> {
    let mut by_key: HashMap<String, Vec<CohortLocation>> = HashMap::new();
    for location in listed {
        if let Some(key) = location.storage_key() {
            by_key
                .entry(key.to_owned())
                .or_default()
                .push(location.clone());
        }
    }
    by_key
}
