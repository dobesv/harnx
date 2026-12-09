//! Find session logs in `SESSIONS_` cohort streams that no session record
//! names, for `harnx list orphan-streams`.
//!
//! A cohort stream holds many sessions' logs, each under its own prefix
//! `slog.<yyyymmdd>.<label>.<storage key>.<incarnation>`, so a stream is never
//! an orphan on its own: its prefixes are. A prefix with entries is an orphan
//! when its storage key has no live record, or when the live record names
//! another location or none, because the session was deleted and created
//! again. Records are read from the stream leader, so a follower that has not
//! applied a just-written record cannot make a live session look orphaned.
//!
//! A stream or subject that does not have the shape a cohort session's log is
//! given is reported and never touched, and so is a prefix whose record names
//! a location that cannot be read: purging a prefix it names could remove
//! another session's log.

use crate::cohort_stream_gc::{old_enough, streams_named_by_records};
use crate::nats_session_log::{list_cohort_prefixes, prefix_tail};
use crate::nats_session_metadata::{metadata_key, recorded_session_log_location};
use crate::session_log_layout::{CohortLocation, CohortStream, COHORT_STREAM_PREFIX};
use crate::session_stream_gc::StreamGcContext;
use anyhow::{anyhow, Result};
use async_nats::jetstream::{
    kv::Operation,
    stream::{Config as StreamConfig, Info as StreamInfo},
};
use std::time::Duration;

/// Why a prefix is an orphan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrphanPrefixKind {
    /// The storage key has no live record.
    NoRecord,
    /// A live record names another location, or none: the session was
    /// created again.
    Superseded,
}

/// One prefix with entries that no session record names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrphanPrefixReport {
    pub stream_name: String,
    pub prefix: String,
    pub storage_key: String,
    pub incarnation: String,
    pub kind: OrphanPrefixKind,
    /// How many entries the prefix holds.
    pub entries: u64,
    pub last_write_unix_secs: u64,
    /// For a [`OrphanPrefixKind::Superseded`] prefix these three describe
    /// the live session, and are for information only.
    pub session_lease_present: bool,
    pub a2a_lease_present: bool,
    pub a2a_unresolved_tasks: bool,
}

/// One cohort stream whose prefixes were listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CohortStreamReport {
    pub stream_name: String,
    pub date: chrono::NaiveDate,
    pub messages: u64,
    pub bytes: u64,
    /// Prefixes with entries, orphaned or not.
    pub prefixes: usize,
    /// For a stream that holds no messages and is old enough to remove,
    /// whether the sweep may delete it; `None` for any other stream, and
    /// for every stream when the records could not all be read.
    pub empty_old: Option<EmptyOldStream>,
}

/// What the sweep will do with an old cohort stream that holds no messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmptyOldStream {
    /// No record names it: the sweep deletes it.
    Eligible,
    /// A record names it, open or closed: it is kept.
    NamedByRecord,
}

/// A cohort stream, subject or prefix that can't be matched to a session.
/// Reported for manual review; never touched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnmappedCohortReport {
    pub stream_name: String,
    /// The subject or prefix the report is about; `None` when it is about
    /// the whole stream.
    pub subject: Option<String>,
    pub reason: String,
}

/// Every `SESSIONS_` stream on one cluster, with the orphan prefixes found in
/// them and what could not be matched to a session.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CohortOrphanInventory {
    pub streams: Vec<CohortStreamReport>,
    pub orphans: Vec<OrphanPrefixReport>,
    pub unmapped: Vec<UnmappedCohortReport>,
}

impl CohortOrphanInventory {
    /// Whether no cohort stream was found at all.
    pub fn is_empty(&self) -> bool {
        self.streams.is_empty() && self.orphans.is_empty() && self.unmapped.is_empty()
    }

    fn report_unmapped(
        &mut self,
        stream_name: &str,
        subject: Option<String>,
        reason: impl Into<String>,
    ) {
        self.unmapped.push(UnmappedCohortReport {
            stream_name: stream_name.to_owned(),
            subject,
            reason: reason.into(),
        });
    }
}

/// What the session record of a prefix's storage key says about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PrefixOwner {
    /// A live record names this location, open or closed.
    Named,
    /// The storage key has no live record.
    NoRecord,
    /// A live record names another location, or none.
    Superseded,
    /// A live record names a location that can't be read.
    Unreadable,
}

/// Whether `config` is named like a cohort stream. Its name and subjects are
/// checked when it is inventoried.
pub(crate) fn is_cohort_stream(config: &StreamConfig) -> bool {
    config.name.starts_with(COHORT_STREAM_PREFIX)
}

/// The orphan prefixes of `streams`, each a `SESSIONS_` stream as a stream
/// listing returned it, and which empty streams are old enough to remove at
/// `now_unix_secs`. The caller lists the streams so one listing can feed the
/// legacy inventory too. A stream whose prefixes can't be listed fails the
/// whole inventory: a listing that failed is never taken for an empty
/// stream.
pub(crate) async fn cohort_inventory(
    ctx: &StreamGcContext,
    streams: &[StreamInfo],
    now_unix_secs: u64,
) -> Result<CohortOrphanInventory> {
    let mut inventory = CohortOrphanInventory::default();
    for info in streams {
        inventory_stream(ctx, &mut inventory, info, now_unix_secs).await?;
    }
    mark_named_streams(ctx, &mut inventory).await;
    Ok(inventory)
}

/// Mark the old, empty streams a record names. The inventory is read-only
/// and does not fail when a record can't be read; it marks no stream then.
async fn mark_named_streams(ctx: &StreamGcContext, inventory: &mut CohortOrphanInventory) {
    let mut empty_old = inventory
        .streams
        .iter_mut()
        .filter(|stream| stream.empty_old.is_some())
        .peekable();
    if empty_old.peek().is_none() {
        return;
    }
    match streams_named_by_records(&ctx.metadata_store).await {
        Ok(named) => {
            for stream in empty_old.filter(|stream| named.contains(&stream.stream_name)) {
                stream.empty_old = Some(EmptyOldStream::NamedByRecord);
            }
        }
        Err(error) => {
            log::warn!(
                "old, empty cohort streams are reported as plain empty: the session records do \
                 not say which streams they name: {error:#}"
            );
            for stream in empty_old {
                stream.empty_old = None;
            }
        }
    }
}

/// Who the session record of `location`'s storage key says owns it, read
/// from the stream leader.
pub(crate) async fn prefix_owner(
    ctx: &StreamGcContext,
    location: &CohortLocation,
) -> Result<PrefixOwner> {
    let storage_key = storage_key_of(location)?;
    let entry = ctx
        .metadata_store
        .leader_entry(&metadata_key(storage_key))
        .await?;
    let Some(entry) = entry.filter(|entry| entry.operation == Operation::Put) else {
        return Ok(PrefixOwner::NoRecord);
    };
    match recorded_session_log_location(&entry.value, storage_key) {
        Ok(Some(recorded)) if same_location(&recorded, location) => Ok(PrefixOwner::Named),
        Ok(_) => Ok(PrefixOwner::Superseded),
        Err(error) => {
            log::warn!(
                "session log '{}' in cohort stream '{}' is kept: the record of session \
                 '{storage_key}' names a log location that can't be read: {error:#}",
                location.prefix,
                location.stream
            );
            Ok(PrefixOwner::Unreadable)
        }
    }
}

/// The same stream, prefix and incarnation; whether either is closed does
/// not matter.
fn same_location(recorded: &CohortLocation, listed: &CohortLocation) -> bool {
    recorded.stream == listed.stream
        && recorded.prefix == listed.prefix
        && recorded.incarnation == listed.incarnation
}

/// The storage key `location`'s prefix ends in.
pub(crate) fn storage_key_of(location: &CohortLocation) -> Result<&str> {
    location.storage_key().ok_or_else(|| {
        anyhow!(
            "session log prefix '{}' does not end in a storage key and incarnation",
            location.prefix
        )
    })
}

async fn inventory_stream(
    ctx: &StreamGcContext,
    inventory: &mut CohortOrphanInventory,
    info: &StreamInfo,
    now_unix_secs: u64,
) -> Result<()> {
    let stream = match mapped_stream(&info.config) {
        Ok(stream) => stream,
        Err(reason) => {
            inventory.report_unmapped(&info.config.name, None, reason);
            return Ok(());
        }
    };
    let listed = list_cohort_prefixes(&ctx.jetstream, &stream).await?;
    inventory.streams.push(CohortStreamReport {
        stream_name: stream.name.clone(),
        date: stream.date,
        messages: info.state.messages,
        bytes: info.state.bytes,
        prefixes: listed.locations.len(),
        // Until a record is found to name it.
        empty_old: (info.state.messages == 0 && old_enough(&stream, now_unix_secs))
            .then_some(EmptyOldStream::Eligible),
    });
    for subject in listed.unparsed {
        inventory.report_unmapped(
            &stream.name,
            Some(subject),
            "the subject is not the first entry of a session log prefix",
        );
    }
    for location in &listed.locations {
        inventory_prefix(ctx, inventory, location).await?;
    }
    Ok(())
}

/// The cohort stream `config` describes, when its name parses, its
/// subjects are exactly the ones a cohort stream is created with, and it
/// has the limits one is created with. `Err` carries the reason it can't be
/// read as one.
pub(crate) fn mapped_stream(config: &StreamConfig) -> std::result::Result<CohortStream, String> {
    let stream = CohortStream::parse(&config.name)
        .ok_or_else(|| "the name is not one a cohort session's log is given".to_string())?;
    let expected = stream.subjects();
    if config.subjects != [expected.as_str()] {
        return Err(format!(
            "the stream's subjects are {:?}, not [\"{expected}\"]",
            config.subjects
        ));
    }
    // A prefix is listed by its entry 1, which is sound only while nothing
    // removes one entry on its own.
    if entry_removing_limits(config) != entry_removing_limits(&stream.stream_config(1)) {
        return Err("its limits can remove entries individually".to_string());
    }
    Ok(stream)
}

/// The age, message count, byte size and per-subject count limits of
/// `config`, any of which could remove one entry of a prefix. Zero or less
/// is no limit: the server reports a count or size it was not given as -1.
fn entry_removing_limits(config: &StreamConfig) -> (Option<Duration>, [Option<i64>; 3]) {
    let limit = |value: i64| (value > 0).then_some(value);
    (
        (!config.max_age.is_zero()).then_some(config.max_age),
        [
            limit(config.max_messages),
            limit(config.max_bytes),
            limit(config.max_messages_per_subject),
        ],
    )
}

async fn inventory_prefix(
    ctx: &StreamGcContext,
    inventory: &mut CohortOrphanInventory,
    location: &CohortLocation,
) -> Result<()> {
    let kind = match prefix_owner(ctx, location).await? {
        PrefixOwner::Named => return Ok(()),
        PrefixOwner::NoRecord => OrphanPrefixKind::NoRecord,
        PrefixOwner::Superseded => OrphanPrefixKind::Superseded,
        PrefixOwner::Unreadable => {
            inventory.report_unmapped(
                &location.stream,
                Some(location.prefix.clone()),
                "the session's record names a log location that can't be read",
            );
            return Ok(());
        }
    };
    inventory
        .orphans
        .extend(report_orphan(ctx, location, kind).await?);
    Ok(())
}

/// The report of an orphan prefix; `None` when its entries are gone since
/// the listing.
async fn report_orphan(
    ctx: &StreamGcContext,
    location: &CohortLocation,
    kind: OrphanPrefixKind,
) -> Result<Option<OrphanPrefixReport>> {
    let Some(tail) = prefix_tail(&ctx.jetstream, location).await? else {
        return Ok(None);
    };
    let storage_key = storage_key_of(location)?;
    let leases = ctx.lease_store.as_ref();
    Ok(Some(OrphanPrefixReport {
        stream_name: location.stream.clone(),
        prefix: location.prefix.clone(),
        storage_key: storage_key.to_owned(),
        incarnation: location.incarnation.clone(),
        kind,
        entries: tail.entries,
        last_write_unix_secs: tail.last_write_unix_secs,
        session_lease_present: crate::remote_session_cleanup::session_lease_present(
            leases,
            storage_key,
        )
        .await?,
        a2a_lease_present: crate::remote_session_cleanup::a2a_lease_present(leases, storage_key)
            .await?,
        a2a_unresolved_tasks: crate::nats_admin::a2a::unresolved(&ctx.metadata_store, storage_key)
            .await?,
    }))
}

#[cfg(test)]
mod tests;
