use crate::{
    config::Config,
    nats_lease::NatsLeaseConfig,
    nats_session_log::stream_name_for_session,
    nats_session_metadata::{metadata_key, SessionMetadataStore, SESSION_METADATA_BUCKET},
    session_log_layout::CohortLocation,
};
use anyhow::{Context, Result};
use async_nats::jetstream::{
    context::{DeleteStreamErrorKind, GetStreamErrorKind, KeyValueErrorKind},
    kv::{Entry, Operation, PurgeErrorKind},
    ErrorCode,
};
use std::error::Error as _;
#[cfg(test)]
mod canonical_deletion_tests;
#[cfg(test)]
mod cohort_deletion_tests;
#[cfg(test)]
mod deletion_tests;

pub(crate) mod a2a;
mod transcript;
use transcript::{ChangedDuringClose, OnChangedRecord};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CanonicalMetadataPurge {
    /// No live canonical record was observed at the start of the cascade.
    Absent,
    Purged,
    /// The conditional purge was rejected; the observed revision is no longer current.
    RevisionChanged,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionDeleteResult {
    /// The session's own stream was deleted, or entries were purged from its
    /// prefix of a cohort stream.
    pub stream_deleted: bool,
    pub lease_deleted: bool,
    pub metadata_keys_deleted: usize,
    pub attachments_deleted: usize,
    pub canonical_metadata: CanonicalMetadataPurge,
}

impl SessionDeleteResult {
    pub fn removed_anything(&self) -> bool {
        self.stream_deleted
            || self.lease_deleted
            || self.metadata_keys_deleted > 0
            || self.attachments_deleted > 0
    }
}

/// Delete exactly one agent's session. A local ID alone is never sufficient.
pub async fn delete_remote_session(
    config: &Config,
    cluster: &str,
    agent: &str,
    session_id: &str,
) -> Result<SessionDeleteResult> {
    anyhow::ensure!(
        !agent.trim().is_empty() && agent != harnx_core::agent_config::TEMP_AGENT_NAME,
        "an explicit agent is required"
    );
    let key = harnx_core::session_identity::session_key(Some(agent), session_id);
    delete_remote_session_by_key(config, cluster, &key).await
}

pub(crate) async fn delete_remote_session_by_key(
    config: &Config,
    cluster: &str,
    session_id: &str,
) -> Result<SessionDeleteResult> {
    let jetstream = config.nats_jetstream(cluster).await?;
    let lease_bucket = load_optional_lease_bucket(config, cluster).await?;
    delete_session_state(&jetstream, lease_bucket, session_id, StreamDeletion::First).await
}

/// When a session deletion removes the session's transcript: its own stream,
/// or its entries in a cohort stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StreamDeletion {
    /// Before the rest. Deleting a legacy session's stream stops appends to
    /// it meanwhile. A cohort session's closed location already stops every
    /// append that reads the record; purging its prefix here stops a writer
    /// still on a cached open location, whose next append finds the prefix
    /// empty and reads the record again.
    First,
    /// After the rest, for an orphan that only its stream lets the GC find
    /// again: a step that fails part way leaves the stream, and with it the
    /// rest of the session, for the next pass.
    Last,
}

/// Everything [`delete_remote_session_by_key`] removes, through handles the
/// caller already holds.
///
/// A cohort session found deleted and created again before its location
/// was closed, or before a location found closed already was read again,
/// keeps everything but the prefix the cascade first read, and
/// the result reports its record as changed
/// ([`SessionMetadataDeletion::finish_superseded`]).
pub(crate) async fn delete_session_state(
    jetstream: &async_nats::jetstream::Context,
    lease_bucket: Option<async_nats::jetstream::kv::Store>,
    session_id: &str,
    stream: StreamDeletion,
) -> Result<SessionDeleteResult> {
    let metadata = SessionMetadataDeletion::begin(jetstream, session_id).await?;
    metadata
        .delete_rest(jetstream, lease_bucket, session_id, stream)
        .await
}

/// The session cascade for a key an orphan sweep found with no record, the
/// stream last. `None` when the key has a live record after all: nothing
/// was read past the record or changed.
///
/// The sweep's own reads of the record come several requests before the
/// cascade, and a session created for the key in between would be deleted
/// with the orphan's leftovers. Deciding on the cascade's own read leaves
/// only a record created after it, which the cascade does not purge,
/// though the rest of the key's state goes.
pub(crate) async fn delete_orphan_session_state(
    jetstream: &async_nats::jetstream::Context,
    lease_bucket: Option<async_nats::jetstream::kv::Store>,
    session_id: &str,
) -> Result<Option<SessionDeleteResult>> {
    let Some(metadata) = SessionMetadataDeletion::begin_orphan(jetstream, session_id).await? else {
        return Ok(None);
    };
    metadata
        .delete_rest(jetstream, lease_bucket, session_id, StreamDeletion::Last)
        .await
        .map(Some)
}

/// Holds the A2A fence during cleanup and remembers which canonical record can
/// be purged once cleanup succeeds, and the cohort log location the cascade
/// read from that record, whose prefix it purges. Carried by
/// [`GuardedSessionDeletion`] to the manual cleanup pass, which finishes the
/// cascade it started.
pub(crate) struct SessionMetadataDeletion {
    metadata: Option<SessionMetadataStore>,
    canonical_revision: Option<u64>,
    cohort_log: Option<CohortLocation>,
    fence: Option<a2a::DeletionFence>,
    /// The session was deleted and created again before the cascade closed
    /// `cohort_log`, so the rest of its state is the new session's.
    superseded: bool,
}

/// The guarded cascade's entry failed when it may already have changed the
/// session: the A2A fence had purged the session's A2A context, or the
/// close of its cohort log failed without saying whether it was written.
/// The error it wraps says why the entry failed.
#[derive(Debug)]
pub(crate) struct EntryFailedPartway(anyhow::Error);

// qual:allow(dry, boilerplate) reason: "The marker rides the anyhow boundary and needs Display; derive_more is not a workspace dependency and a macro for one impl is more boilerplate than the impl."
impl std::fmt::Display for EntryFailedPartway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the cleanup may have removed part of the session before it stopped")
    }
}

impl std::error::Error for EntryFailedPartway {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_ref())
    }
}

/// Guarded entry into the deletion cascade for the manual expired-session
/// cleanup pass: the freshly read canonical revision must match the listed
/// revision the caller selected the candidate by. `RevisionChanged` means
/// nothing was mutated and no attempt is charged; `Started` means the
/// revision matched, the A2A fence is held and any cohort location the
/// record names is closed, so the cascade is committed from here
/// ([`GuardedSessionDeletion::finish`] must run). A record that changes
/// between the revision check and the close fails the entry instead, after
/// the fence and before anything else; when the fence had something to
/// purge, the error is an [`EntryFailedPartway`].
pub(crate) enum GuardedSessionDeletion {
    RevisionChanged { missing: bool },
    Started(Box<SessionMetadataDeletion>),
}

impl SessionMetadataDeletion {
    async fn begin(jetstream: &async_nats::jetstream::Context, session_id: &str) -> Result<Self> {
        let (mut deletion, entry) = Self::read_record(jetstream, session_id).await?;
        deletion.fence_and_close(session_id, entry).await?;
        Ok(deletion)
    }

    /// [`begin`] for a key an orphan sweep found with no record: `None`,
    /// before the A2A fence or anything else, when the record read here is
    /// live.
    async fn begin_orphan(
        jetstream: &async_nats::jetstream::Context,
        session_id: &str,
    ) -> Result<Option<Self>> {
        let (mut deletion, None) = Self::read_record(jetstream, session_id).await? else {
            return Ok(None);
        };
        deletion.fence_and_close(session_id, None).await?;
        Ok(Some(deletion))
    }

    /// A deletion that has changed nothing yet, and the session's live
    /// canonical record read from the stream leader, if it has one.
    async fn read_record(
        jetstream: &async_nats::jetstream::Context,
        session_id: &str,
    ) -> Result<(Self, Option<Entry>)> {
        let deletion = Self {
            metadata: a2a::metadata(jetstream).await?,
            canonical_revision: None,
            cohort_log: None,
            fence: None,
            superseded: false,
        };
        let Some(store) = &deletion.metadata else {
            return Ok((deletion, None));
        };
        let key = metadata_key(session_id);
        let entry = store
            .leader_entry(&key)
            .await
            .with_context(|| format!("Failed to inspect session metadata key '{key}'"))?
            .filter(|entry| entry.operation == Operation::Put);
        Ok((deletion, entry))
    }

    /// Take the A2A fence, then close the cohort log location `entry`, the
    /// record [`Self::read_record`] read, names. Nothing but the log
    /// location is decoded, and a location that can't be read is only
    /// logged: an operator can still delete malformed metadata.
    async fn fence_and_close(&mut self, session_id: &str, entry: Option<Entry>) -> Result<()> {
        let Some(store) = &self.metadata else {
            return Ok(());
        };
        self.canonical_revision = entry.as_ref().map(|entry| entry.revision);
        self.fence = a2a::fence(store, session_id).await?;
        if let Err(error) = self
            .close_recorded_log(session_id, entry, OnChangedRecord::Retry)
            .await
        {
            return Err(self.release_fence(error).await);
        }
        Ok(())
    }

    /// The cascade after [`begin`] or [`begin_orphan`]: the transcript at
    /// `stream`'s step, the leftovers, the A2A cleanup and the conditional
    /// purge of the record read, or only the prefix first read when the
    /// session was found created again.
    async fn delete_rest(
        mut self,
        jetstream: &async_nats::jetstream::Context,
        lease_bucket: Option<async_nats::jetstream::kv::Store>,
        session_id: &str,
        stream: StreamDeletion,
    ) -> Result<SessionDeleteResult> {
        if self.superseded {
            return self.finish_superseded(jetstream).await;
        }
        let mut stream_deleted = stream == StreamDeletion::First
            && self.delete_transcript(jetstream, session_id).await?;
        let mut result = delete_session_leftovers(jetstream, lease_bucket, session_id).await?;
        self.finish_a2a(session_id).await?;
        if stream == StreamDeletion::Last {
            stream_deleted = self.delete_transcript(jetstream, session_id).await?;
        }
        result.stream_deleted = stream_deleted;
        result.canonical_metadata = self.purge_canonical(session_id).await?;
        result.metadata_keys_deleted +=
            usize::from(result.canonical_metadata == CanonicalMetadataPurge::Purged);
        Ok(result)
    }

    /// [`begin`]'s manual-cleanup counterpart: the freshly read canonical
    /// revision must equal the revision the caller listed the candidate by,
    /// closing the gap between the caller's own re-read and this cascade's
    /// own revision read. Existing callers keep [`begin`]'s behavior.
    /// A missing metadata store is a revision change: the bucket the
    /// candidate was listed from is gone, so there is nothing to guard.
    ///
    /// The close does not retry: a record written after the revision check
    /// may be a session that became active again, which the cleanup must
    /// not close at its newer revision. The entry fails with an error, which
    /// the caller charges as an attempt, and the session is picked up again
    /// on a later pass. So a guarded cascade is never superseded. A close
    /// that fails after the fence took the session's A2A state, or that may
    /// have been written, fails as an [`EntryFailedPartway`]; a close
    /// refused for a changed record with no A2A state changed nothing.
    /// Either way, a fence taken is released before the error is returned,
    /// so the later pass is not refused for it.
    async fn begin_guarded(
        jetstream: &async_nats::jetstream::Context,
        session_id: &str,
        expected_revision: u64,
    ) -> Result<GuardedSessionDeletion> {
        let mut deletion = Self {
            metadata: a2a::metadata(jetstream).await?,
            canonical_revision: None,
            cohort_log: None,
            fence: None,
            superseded: false,
        };
        let Some(store) = &deletion.metadata else {
            return Ok(GuardedSessionDeletion::RevisionChanged { missing: true });
        };
        // Only the log location is decoded, after the fence: an operator can
        // still delete malformed metadata.
        let key = metadata_key(session_id);
        let entry = store
            .leader_entry(&key)
            .await
            .with_context(|| format!("Failed to inspect session metadata key '{key}'"))?;
        let Some(entry) = entry.filter(|entry| entry.operation == Operation::Put) else {
            return Ok(GuardedSessionDeletion::RevisionChanged { missing: true });
        };
        if entry.revision != expected_revision {
            return Ok(GuardedSessionDeletion::RevisionChanged { missing: false });
        }
        deletion.canonical_revision = Some(entry.revision);
        deletion.fence = a2a::fence(store, session_id).await?;
        if let Err(error) = deletion
            .close_recorded_log(session_id, Some(entry), OnChangedRecord::Fail)
            .await
        {
            let refused = error.chain().any(|cause| cause.is::<ChangedDuringClose>());
            let fenced = deletion.fence.is_some();
            let error = deletion.release_fence(error).await;
            if !fenced && refused {
                return Err(error);
            }
            return Err(EntryFailedPartway(error).into());
        }
        Ok(GuardedSessionDeletion::Started(Box::new(deletion)))
    }

    async fn finish_a2a(&mut self, session_id: &str) -> Result<()> {
        if let (Some(fence), Some(metadata)) = (self.fence.take(), &self.metadata) {
            fence.finish(metadata, session_id).await?;
        }
        Ok(())
    }

    /// Let A2A workers in again, without finishing the fence, after the
    /// entry failed with `error`, and return that error. A fence that is
    /// only dropped releases its lease from a task it spawns, so a retry
    /// started at once could find the fence still held and be refused. A
    /// release that fails too is added to `error` as context, so the entry's
    /// own failure is still the one reported and classified.
    async fn release_fence(&mut self, error: anyhow::Error) -> anyhow::Error {
        let Some(fence) = self.fence.take() else {
            return error;
        };
        match fence.release().await {
            Ok(()) => error,
            Err(release_error) => error.context(format!(
                "the A2A fence release also failed: {release_error:#}"
            )),
        }
    }

    async fn purge_canonical(self, session_id: &str) -> Result<CanonicalMetadataPurge> {
        let (Some(metadata), Some(revision)) = (self.metadata, self.canonical_revision) else {
            // Orphan cleanup (or a retry) must not mark an absent key or purge a later PUT.
            return Ok(CanonicalMetadataPurge::Absent);
        };
        let key = metadata_key(session_id);
        match harnx_nats_common::markers::purge(metadata.kv_store(), &key, Some(revision)).await {
            Ok(()) => Ok(CanonicalMetadataPurge::Purged),
            Err(error) if error.kind() == PurgeErrorKind::WrongLastRevision => {
                log::warn!(
                    "skipped canonical session metadata purge: key={key} observed_revision={revision} no longer current"
                );
                Ok(CanonicalMetadataPurge::RevisionChanged)
            }
            Err(error) => {
                Err(error).with_context(|| format!("Failed to delete session metadata key '{key}'"))
            }
        }
    }
}

impl GuardedSessionDeletion {
    /// Run the rest of the deletion cascade after [`begin_guarded`] accepted
    /// the candidate and closed any cohort log location its record names:
    /// the transcript first (the session's stream, or its cohort prefix),
    /// then lease/journal/metadata/checkpoint/plans/media leftovers, A2A
    /// fence release, and the final canonical CAS.
    /// The same order and final CAS as [`delete_session_state`]; a failure
    /// part way leaves the session discoverable and retryable, exactly as the
    /// existing cascade does. Unlike it, there is no superseded cascade to
    /// finish here: [`SessionMetadataDeletion::begin_guarded`] fails on any
    /// change to the record before the close lands.
    pub(crate) async fn finish(
        self,
        jetstream: &async_nats::jetstream::Context,
        lease_bucket: Option<async_nats::jetstream::kv::Store>,
        session_id: &str,
    ) -> Result<SessionDeleteResult> {
        let GuardedSessionDeletion::Started(mut metadata) = self else {
            anyhow::bail!("guarded deletion cascade finished before it started");
        };
        let stream_deleted = metadata.delete_transcript(jetstream, session_id).await?;
        let mut result = delete_session_leftovers(jetstream, lease_bucket, session_id).await?;
        metadata.finish_a2a(session_id).await?;
        result.stream_deleted = stream_deleted;
        result.canonical_metadata = metadata.purge_canonical(session_id).await?;
        result.metadata_keys_deleted +=
            usize::from(result.canonical_metadata == CanonicalMetadataPurge::Purged);
        Ok(result)
    }

    /// The manual cleanup pass's guarded cascade entry. Charge the caller's
    /// attempt budget around this call: a revision change refunds it (a
    /// read-only skip), everything else — including an A2A fence refusal
    /// carried as [`a2a::FenceRefused`] — consumes it.
    pub(crate) async fn begin(
        jetstream: &async_nats::jetstream::Context,
        session_id: &str,
        expected_revision: u64,
    ) -> Result<Self> {
        SessionMetadataDeletion::begin_guarded(jetstream, session_id, expected_revision).await
    }
}

/// A session's lease, journal rows, metadata keys, attachments, plans and
/// private interaction checkpoint records.
async fn delete_session_leftovers(
    jetstream: &async_nats::jetstream::Context,
    lease_bucket: Option<async_nats::jetstream::kv::Store>,
    session_id: &str,
) -> Result<SessionDeleteResult> {
    let lease_deleted = delete_session_lease(lease_bucket, session_id).await?;
    purge_session_journal(jetstream, session_id).await?;
    let metadata_keys_deleted = purge_session_metadata(jetstream, session_id).await?;
    // The checkpoint bucket has no TTL: deleting the session is the only thing
    // that retires unfinished rounds' private records.
    purge_session_checkpoints(jetstream, session_id).await?;
    // delete_owner removes media and plans, legacy attachments included.
    let attachments_deleted = harnx_blob_store::delete_owner(jetstream, session_id).await?;
    Ok(SessionDeleteResult {
        stream_deleted: false,
        lease_deleted,
        metadata_keys_deleted,
        attachments_deleted,
        canonical_metadata: CanonicalMetadataPurge::Absent,
    })
}

/// Purge the session's private interaction checkpoint records: the round-start
/// ownership proofs, attempt/dispatch records, private result snapshots and
/// their retained-byte reservations. The bucket is opened without creating
/// it, because an absent bucket has nothing to purge. Any failure propagates
/// so a partially completed deletion stays discoverable and can be retried;
/// re-running the purge, like every other step of the cascade, is safe.
async fn purge_session_checkpoints(
    jetstream: &async_nats::jetstream::Context,
    session_id: &str,
) -> Result<()> {
    let Some(store) =
        crate::interaction_checkpoint::store::CheckpointStore::open_existing(jetstream).await?
    else {
        return Ok(());
    };
    store.purge_session(session_id).await
}

async fn purge_session_journal(
    jetstream: &async_nats::jetstream::Context,
    session_id: &str,
) -> Result<()> {
    match jetstream
        .get_key_value(harnx_toolset_server::invocation_journal::BUCKET)
        .await
    {
        Ok(store) => {
            harnx_toolset_server::invocation_journal::InvocationJournal::from_store(
                jetstream, store,
            )
            .purge_session(session_id)
            .await
        }
        Err(error) if kv_bucket_missing(&error) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

async fn purge_session_metadata(
    jetstream: &async_nats::jetstream::Context,
    session_id: &str,
) -> Result<usize> {
    let store = match jetstream.get_key_value(SESSION_METADATA_BUCKET).await {
        Ok(store) => store,
        Err(error) if kv_bucket_missing(&error) => return Ok(0),
        Err(error) => return Err(error).context("failed to open session metadata for deletion"),
    };
    SessionMetadataStore::from_store(store, jetstream.client().clone())
        .purge_session_prefix_except_metadata(session_id)
        .await
}

async fn load_optional_lease_bucket(
    config: &Config,
    cluster: &str,
) -> Result<Option<async_nats::jetstream::kv::Store>> {
    match config.nats_kv_bucket(cluster, "harnx_leases").await {
        Ok(bucket) => Ok(Some(bucket)),
        Err(error) => {
            // Check if error chain contains a KeyValueError with bucket-not-found
            if error
                .chain()
                .find_map(|cause| {
                    cause.downcast_ref::<async_nats::jetstream::context::KeyValueError>()
                })
                .is_some_and(kv_bucket_missing)
            {
                Ok(None)
            } else {
                Err(error)
            }
        }
    }
}

/// Delete one session's own JetStream stream by its storage key; only a
/// legacy session has one. The deletion cascade reaches it through
/// `delete_transcript`, which also purges a cohort session's log, and so
/// does orphan-stream reconciliation, through
/// [`delete_orphan_session_state`].
pub(crate) async fn delete_session_stream(
    jetstream: &async_nats::jetstream::Context,
    storage_key: &str,
) -> Result<bool> {
    let stream_name = stream_name_for_session(storage_key);
    match jetstream.delete_stream(&stream_name).await {
        Ok(_) => Ok(true),
        Err(error) if delete_stream_missing(&error.kind()) => Ok(false),
        Err(error) => Err(error).with_context(|| {
            format!("Failed to delete session stream '{stream_name}' for '{storage_key}'")
        }),
    }
}

/// Remove the session's lease, leaving a purge marker that expires. A marker
/// already on the key is replaced too, so one an older build left without a
/// TTL goes with its session. The purge is conditioned on the revision read
/// here, so a lease taken or renewed meanwhile fails the deletion, which can
/// be retried, instead of being removed from under its holder. `true` means a
/// live lease was removed.
async fn delete_session_lease(
    lease_bucket: Option<async_nats::jetstream::kv::Store>,
    session_id: &str,
) -> Result<bool> {
    let Some(lease_bucket) = lease_bucket else {
        return Ok(false);
    };
    let config = NatsLeaseConfig::default();
    let lease_key = config.key_for_session(session_id);
    let entry = harnx_nats_common::leader_reads::entry(&lease_bucket, &lease_key)
        .await
        .with_context(|| format!("Failed to inspect session lease key '{lease_key}'"))?;
    let Some(entry) = entry else {
        return Ok(false);
    };
    lease_bucket
        .purge_expect_revision_with_ttl(&lease_key, entry.revision, config.tombstone_ttl)
        .await
        .with_context(|| format!("Failed to delete session lease key '{lease_key}'"))?;
    Ok(entry.operation == Operation::Put)
}

/// Whether a get-stream error means the stream does not exist.
pub(crate) fn stream_missing(kind: &GetStreamErrorKind) -> bool {
    match kind {
        GetStreamErrorKind::JetStream(error) => error.kind() == ErrorCode::STREAM_NOT_FOUND,
        _ => false,
    }
}

/// Whether a delete-stream error means the stream does not exist.
pub(crate) fn delete_stream_missing(kind: &DeleteStreamErrorKind) -> bool {
    match kind {
        DeleteStreamErrorKind::JetStream(error) => error.kind() == ErrorCode::STREAM_NOT_FOUND,
        _ => false,
    }
}

/// Check if an async_nats KeyValueError indicates a missing bucket (stream not found).
pub fn kv_bucket_missing(error: &async_nats::jetstream::context::KeyValueError) -> bool {
    match error.kind() {
        KeyValueErrorKind::GetBucket => error
            .source()
            .and_then(|source| {
                source.downcast_ref::<async_nats::jetstream::context::GetStreamError>()
            })
            .is_some_and(|stream_error| stream_missing(&stream_error.kind())),
        _ => false,
    }
}
