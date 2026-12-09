//! A session's transcript in the deletion cascade.
//!
//! A legacy session's log is a stream of its own, and deleting the stream is
//! what stops appends to it. A cohort session's log shares its stream with
//! other sessions, so the cascade first marks the location the canonical
//! record names as closed, and later purges the entries under its prefix.
//! Every append that reads the record then refuses the session as deleted,
//! and so does every read except those that load entries through a handle
//! that only opens logs, which answer an empty log. The close is written to the
//! record itself, so it runs while the record is still there: right after
//! the A2A fence lets the deletion go ahead, and never before, because a
//! deletion the fence refuses must leave the session usable.

use super::{
    delete_session_stream, CanonicalMetadataPurge, SessionDeleteResult, SessionMetadataDeletion,
};
use crate::nats_session_log::purge_cohort_log;
use crate::nats_session_metadata::{
    metadata_key, recorded_log_to_close, RecordedLog, SessionMetadataStore,
};
use crate::session_log_layout::CohortLocation;
use anyhow::{bail, Context as _, Result};
use async_nats::jetstream::{kv, Context};
use bytes::Bytes;

/// How many times the record may change under the close before the deletion
/// gives up and leaves it for a retry.
const CLOSE_CONFLICTS: usize = 3;

/// What closing the location does when the record changed after the
/// cascade read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OnChangedRecord {
    /// Read the record again, and close it while it still names the
    /// location first read, a few times at most: a deletion asked for by
    /// name goes ahead over a metadata patch. A location first read closed
    /// is read once more, as the record may have been removed or written
    /// again by a session created again while the fence was taken.
    Retry,
    /// Fail the deletion. The manual cleanup chose the session by the
    /// revision it listed, and a record written since may belong to a
    /// session that became active again; the cleanup picks the session up
    /// again on a later pass.
    Fail,
}

/// The record changed after the manual cleanup read it, so the close
/// refused to go on and wrote nothing.
#[derive(Debug)]
pub(super) struct ChangedDuringClose {
    key: String,
}

// qual:allow(dry, boilerplate) reason: "The refusal rides the anyhow boundary with the words the cleanup has always reported; derive_more is not a workspace dependency and a macro for one impl is more boilerplate than the impl."
impl std::fmt::Display for ChangedDuringClose {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "session metadata key '{}' changed while the cleanup was closing its log; the session is left for a later pass",
            self.key
        )
    }
}

impl std::error::Error for ChangedDuringClose {}

impl SessionMetadataDeletion {
    /// Close the cohort location `entry`, the live canonical record the
    /// cascade read, names, and remember it for [`Self::delete_transcript`].
    ///
    /// A legacy record, or none, has nothing to close. A location that can't
    /// be read is logged and left alone: it must not stop an operator from
    /// deleting the session, and purging a prefix it names could remove
    /// another session's log. A location already closed is remembered as it
    /// is. Writing the close moves the revision the record is purged at to
    /// the one written.
    ///
    /// When the record changes before the close lands, `on_change` decides.
    /// [`OnChangedRecord::Fail`] fails at once with [`ChangedDuringClose`],
    /// and nothing but the A2A fence has run. [`OnChangedRecord::Retry`]
    /// reads the record again and closes it while it still names the same
    /// location. A record that is gone was removed by another deletion, and
    /// the cascade goes on, as every step is safe to repeat. A live record
    /// that names another location, or none, belongs to a session deleted
    /// and created again meanwhile: the deletion that let it be created
    /// again removed everything of the old incarnation but the prefix first
    /// read, so the cascade is marked superseded and
    /// [`Self::finish_superseded`] purges only that prefix.
    ///
    /// A location already closed when first read has no close, and so no
    /// compare-and-swap to show the record changed while the fence was
    /// taken; without a check, the cascade would remove a session created
    /// again meanwhile. So the record is read once more: in
    /// [`OnChangedRecord::Fail`] mode a record no longer live at the
    /// revision read fails with [`ChangedDuringClose`], and in
    /// [`OnChangedRecord::Retry`] mode the record read again is taken as a
    /// changed record is above, closed if it now names the location open.
    pub(super) async fn close_recorded_log(
        &mut self,
        session_id: &str,
        entry: Option<kv::Entry>,
        on_change: OnChangedRecord,
    ) -> Result<()> {
        let (Some(store), Some(mut entry)) = (&self.metadata, entry) else {
            return Ok(());
        };
        let mut recorded = match recorded_log_to_close(&entry.value, session_id) {
            Ok(Some(recorded)) => recorded,
            Ok(None) => return Ok(()),
            Err(error) => {
                log::warn!(
                    "deleting session '{session_id}' without closing or purging a cohort log: its recorded log location can't be read: {error:#}"
                );
                return Ok(());
            }
        };
        let first = recorded.location.clone();
        self.cohort_log = Some(first.clone());
        let key = metadata_key(session_id);
        if recorded.closed_record.is_none() {
            match on_change {
                OnChangedRecord::Fail => ensure_unchanged(store, &key, entry.revision).await?,
                OnChangedRecord::Retry => {
                    let again = read_again(store, &key, session_id, &first).await?;
                    let Some(again) = again.same_location(&mut self.superseded) else {
                        return Ok(());
                    };
                    (entry, recorded) = again;
                }
            }
        }
        let mut conflicts = 0;
        loop {
            let Some(closed_record) = recorded.closed_record else {
                self.canonical_revision = Some(entry.revision);
                return Ok(());
            };
            if let Some(revision) = write_close(store, &key, closed_record, entry.revision).await? {
                self.canonical_revision = Some(revision);
                return Ok(());
            }
            if on_change == OnChangedRecord::Fail {
                return Err(ChangedDuringClose { key }.into());
            }
            conflicts += 1;
            if conflicts == CLOSE_CONFLICTS {
                bail!(
                    "session metadata key '{key}' changed {CLOSE_CONFLICTS} times while the deletion closed its log; retry the deletion"
                );
            }
            let again = read_again(store, &key, session_id, &first).await?;
            let Some(again) = again.same_location(&mut self.superseded) else {
                return Ok(());
            };
            (entry, recorded) = again;
        }
    }

    /// The end of a cascade that found its session deleted and created
    /// again before it closed the location it read, or before it read again
    /// a location it found closed already. Everything else the
    /// cascade would remove (the session's own stream, lease, journal,
    /// metadata keys, checkpoints, plans, media and A2A rows) is keyed by
    /// the session ID, so it belongs to the new session now; the deletion
    /// that let the session be created again already removed the old
    /// incarnation's. Only the prefix first read is purged, which no record
    /// names any more. The A2A fence is released without finishing it, and
    /// the record, which is the new session's, is reported as changed.
    pub(super) async fn finish_superseded(
        mut self,
        jetstream: &Context,
    ) -> Result<SessionDeleteResult> {
        let purged = match &self.cohort_log {
            Some(location) => purge_cohort_log(jetstream, location).await?,
            None => 0,
        };
        if let Some(fence) = self.fence.take() {
            fence.release().await?;
        }
        Ok(SessionDeleteResult {
            stream_deleted: purged > 0,
            lease_deleted: false,
            metadata_keys_deleted: 0,
            attachments_deleted: 0,
            canonical_metadata: CanonicalMetadataPurge::RevisionChanged,
        })
    }

    /// The session's own stream deleted, or entries purged from its cohort prefix.
    ///
    /// The stream is asked for whatever the record said: a cohort session
    /// never has one, but a session without a readable record may, and one
    /// request settles it. A cascade that found the session created again
    /// does not come here, as the stream would be the new session's:
    /// [`Self::finish_superseded`] purges the prefix alone.
    pub(super) async fn delete_transcript(
        &self,
        jetstream: &Context,
        session_id: &str,
    ) -> Result<bool> {
        let stream_deleted = delete_session_stream(jetstream, session_id).await?;
        let Some(location) = &self.cohort_log else {
            return Ok(stream_deleted);
        };
        let purged = purge_cohort_log(jetstream, location).await?;
        Ok(stream_deleted || purged > 0)
    }
}

/// Write `closed_record` under `key` if its revision is still `revision`:
/// the revision written, or `None` when the record changed meanwhile.
async fn write_close(
    store: &SessionMetadataStore,
    key: &str,
    closed_record: Bytes,
    revision: u64,
) -> Result<Option<u64>> {
    match harnx_nats_common::cas::update(store.kv_store(), key.to_owned(), closed_record, revision)
        .await
    {
        Ok(written) => Ok(Some(written)),
        Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => Ok(None),
        Err(error) => Err(error)
            .with_context(|| format!("Failed to close the session log recorded in '{key}'")),
    }
}

/// Fail with [`ChangedDuringClose`] unless the record under `key` is still
/// live at `revision`.
async fn ensure_unchanged(store: &SessionMetadataStore, key: &str, revision: u64) -> Result<()> {
    let entry = store
        .leader_entry(key)
        .await
        .with_context(|| format!("Failed to inspect session metadata key '{key}'"))?;
    if entry
        .is_some_and(|entry| entry.operation == kv::Operation::Put && entry.revision == revision)
    {
        return Ok(());
    }
    Err(ChangedDuringClose {
        key: key.to_owned(),
    }
    .into())
}

/// What the record stored under a key holds when the close found it
/// changed, or when the location first read was closed already.
enum ReadAgain {
    /// A live record naming the location first read: the same stream,
    /// prefix and incarnation. The close is tried again at its revision, or
    /// a location still closed is taken as it is.
    SameLocation(Box<(kv::Entry, RecordedLog)>),
    /// No live record: another deletion removed it.
    Gone,
    /// A live record naming another location, none, or one that can't be
    /// read: the session was deleted and created again.
    CreatedAgain,
}

impl ReadAgain {
    /// The record to go on with, when it still names the location first
    /// read. Otherwise the cascade stops closing: a record that is gone was
    /// removed by another deletion, and the cascade goes on, as every step
    /// is safe to repeat; a session created again marks it `superseded`.
    fn same_location(self, superseded: &mut bool) -> Option<(kv::Entry, RecordedLog)> {
        match self {
            Self::SameLocation(again) => Some(*again),
            Self::Gone => None,
            Self::CreatedAgain => {
                *superseded = true;
                None
            }
        }
    }
}

/// The record stored under `key` now, measured against `first`, the
/// location the cascade read.
async fn read_again(
    store: &SessionMetadataStore,
    key: &str,
    session_id: &str,
    first: &CohortLocation,
) -> Result<ReadAgain> {
    let entry = store
        .leader_entry(key)
        .await
        .with_context(|| format!("Failed to inspect session metadata key '{key}'"))?;
    let Some(entry) = entry.filter(|entry| entry.operation == kv::Operation::Put) else {
        return Ok(ReadAgain::Gone);
    };
    let recorded = match recorded_log_to_close(&entry.value, session_id) {
        Ok(Some(recorded)) => recorded,
        Ok(None) => return Ok(ReadAgain::CreatedAgain),
        Err(error) => {
            log::warn!(
                "deleting session '{session_id}' found its record changed, and the log location it now names can't be read; taking the session for one created again, and leaving it: {error:#}"
            );
            return Ok(ReadAgain::CreatedAgain);
        }
    };
    let location = &recorded.location;
    let same = location.stream == first.stream
        && location.prefix == first.prefix
        && location.incarnation == first.incarnation;
    Ok(if same {
        ReadAgain::SameLocation(Box::new((entry, recorded)))
    } else {
        ReadAgain::CreatedAgain
    })
}
