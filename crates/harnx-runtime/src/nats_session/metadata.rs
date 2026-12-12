use anyhow::{Context, Result};
use std::future::Future;

use crate::nats_session_log::NatsSessionLog;
use crate::nats_session_metadata::{
    MetadataRecord, SessionInitializer, SessionMetadata, SessionMetadataStore,
};
use crate::session_log_layout::SessionLogLayout;

/// Result of trying to reserve a resolved session ID. A returned record is the
/// canonical record to authorize, regardless of who attempted the reservation.
#[derive(Debug)]
pub enum SessionMetadataClaim {
    /// Canonical metadata and its initial activity were created.
    Created(MetadataRecord),
    /// Canonical metadata already exists. No activity repair was performed.
    Existing(MetadataRecord),
    /// A transcript exists, but a leader reread found no metadata: the
    /// session's own stream, for either layout.
    Orphaned,
    /// The metadata create collided, but a leader reread found no winner.
    Vanished,
}

/// Reserve metadata for an explicit local ID, or read the canonical record.
///
/// `store` selects the resolved cluster, and `initializer` supplies the resolved
/// agent and initial properties (including any trusted user identity stamps).
/// `session_id` is used as-is and must not be blank. The transcript is only
/// checked for existence: the session's own stream, even an empty one, for
/// either layout. Without metadata it blocks a claim. No transcript is
/// created or appended to, and an existing record and its activity are left
/// unchanged. Broker failures are returned as errors, and so is a new
/// cohort session for an agent whose name can't form a stream name.
pub async fn create_or_read_session_metadata(
    store: &SessionMetadataStore,
    session_id: &str,
    initializer: &SessionInitializer,
) -> Result<SessionMetadataClaim> {
    anyhow::ensure!(
        !session_id.trim().is_empty(),
        "session ID must not be blank"
    );
    let log = NatsSessionLog::new(
        store.jetstream().clone(),
        initializer.session_key(session_id),
    );
    create_or_read_metadata(
        store,
        session_id,
        initializer,
        log.own_stream_exists(),
        |initializer| std::future::ready(Ok(initializer)),
    )
    .await
}

/// The claim-bearing metadata open: callers that must know whether this call
/// created the record (sub-agent creation metadata) get the real
/// [`SessionMetadataClaim`] instead of a collapsed `()` outcome. Existing
/// records repair activity before use; legacy or inconsistent sessions and
/// create races without a winner stay errors.
pub(super) async fn ensure_session_metadata_claim<F, Fut>(
    store: &SessionMetadataStore,
    transcript: &NatsSessionLog,
    session_id: &str,
    initializer: &SessionInitializer,
    prepare: F,
) -> Result<SessionMetadataClaim>
where
    F: FnOnce(SessionInitializer) -> Fut,
    Fut: Future<Output = Result<SessionInitializer>>,
{
    // Legacy opens reject only a nonempty transcript without metadata, and
    // repair activity before use. Keep both behaviors out of the claim path.
    // A cohort claim uses this probe only when its own stream exists, which
    // makes the new session a legacy one.
    let has_entries = async {
        let entries = transcript
            .load_events_async()
            .await
            .context("failed to inspect transcript before creating session metadata")?;
        Ok(!entries.is_empty())
    };
    // This constructor runs inside deep TUI futures. Keep the nested probe
    // and KV futures off their stack.
    Box::pin(create_or_read_metadata(
        store,
        session_id,
        initializer,
        has_entries,
        prepare,
    ))
    .await
}

/// Same nonempty-orphan predicate as legacy open, without decoding history.
/// A cohort claim uses this probe only when the session's own stream exists,
/// which makes the new session a legacy one, as [`create_or_read_metadata`]
/// does for every caller.
pub(super) async fn ensure_observed_metadata_claim<F, Fut>(
    store: &SessionMetadataStore,
    session_id: &str,
    initializer: &SessionInitializer,
    prepare: F,
) -> Result<SessionMetadataClaim>
where
    F: FnOnce(SessionInitializer) -> Fut,
    Fut: Future<Output = Result<SessionInitializer>>,
{
    let log = NatsSessionLog::new(
        store.jetstream().clone(),
        initializer.session_key(session_id),
    );
    Box::pin(create_or_read_metadata(
        store,
        session_id,
        initializer,
        log.own_stream_holds_entries(),
        prepare,
    ))
    .await
}

async fn create_or_read_metadata<F, Fut>(
    store: &SessionMetadataStore,
    session_id: &str,
    initializer: &SessionInitializer,
    probe_transcript: impl Future<Output = Result<bool>>,
    prepare: F,
) -> Result<SessionMetadataClaim>
where
    F: FnOnce(SessionInitializer) -> Fut,
    Fut: Future<Output = Result<SessionInitializer>>,
{
    let key = initializer.session_key(session_id);
    if let Some(record) = store.get(&key).await? {
        return existing(record, initializer);
    }
    let resolved = store.creation_initializer(initializer)?;
    let (initializer, orphaned) = claim_layout(store, &key, resolved, probe_transcript).await?;
    if orphaned {
        return orphaned_unless_recorded(store, &key, &initializer).await;
    }
    // Failed preparation or a lost create acknowledgement may race a
    // successful creator. All winners return through the same claim path.
    let failure = match prepare_and_create(store, session_id, &initializer, prepare).await {
        Ok(Some(record)) => return Ok(SessionMetadataClaim::Created(record)),
        Ok(None) => None,
        Err(error) => Some(error),
    };
    let Some(winner) = store.get(&key).await? else {
        return match failure {
            Some(error) => Err(error),
            None => Ok(SessionMetadataClaim::Vanished),
        };
    };
    existing(winner, &initializer)
}

/// The initializer a new record is built from, and whether the caller's
/// probe found a transcript that blocks the claim. `initializer` has been
/// resolved by `creation_initializer`.
async fn claim_layout(
    store: &SessionMetadataStore,
    key: &str,
    initializer: SessionInitializer,
    probe_transcript: impl Future<Output = Result<bool>>,
) -> Result<(SessionInitializer, bool)> {
    // A cohort session never has a stream of its own: every operation that
    // looks at the session's own stream first would take it for a legacy
    // one, so no cohort record is written for a key whose own stream exists
    // when this check runs. A handle that may create that stream can still
    // do so between this check and the record's creation, since it reads
    // the record, finds none, and creates the stream. A key whose stream
    // exists gets a legacy session instead, under the legacy rules of the
    // caller's probe, rather than a refusal: reading a session that has no
    // record yet creates an empty stream of its own, and refusing would
    // leave a name someone looked at before creating it unusable until the
    // sweep removes that stream.
    let initializer = match initializer.log_layout() {
        SessionLogLayout::Cohort
            if !NatsSessionLog::new(store.jetstream().clone(), key)
                .own_stream_exists()
                .await? =>
        {
            return Ok((initializer, false));
        }
        SessionLogLayout::Cohort => initializer.with_log_layout(SessionLogLayout::Legacy)?,
        SessionLogLayout::Legacy => initializer,
    };
    // A legacy claim looks for a transcript with the caller's probe and
    // nothing else.
    Ok((initializer, probe_transcript.await?))
}

/// The record this claim created, or `None` when another creator's record
/// was there first.
async fn prepare_and_create<F, Fut>(
    store: &SessionMetadataStore,
    session_id: &str,
    initializer: &SessionInitializer,
    prepare: F,
) -> Result<Option<MetadataRecord>>
where
    F: FnOnce(SessionInitializer) -> Fut,
    Fut: Future<Output = Result<SessionInitializer>>,
{
    let prepared = prepare(initializer.clone()).await?;
    // The probe before this was chosen for the layout `initializer` was
    // resolved to, so preparation must not swap it for the other one.
    anyhow::ensure!(
        prepared.log_layout() == initializer.log_layout(),
        "preparing session '{session_id}' changed its log layout"
    );
    let metadata = SessionMetadata::new(session_id, prepared);
    Ok(store
        .create(&metadata)
        .await?
        .map(|revision| MetadataRecord { metadata, revision }))
}

/// A transcript exists but the first read found no record. A creator may
/// have reserved metadata and written its transcript since then, so check
/// the leader again before calling it an orphan.
async fn orphaned_unless_recorded(
    store: &SessionMetadataStore,
    key: &str,
    initializer: &SessionInitializer,
) -> Result<SessionMetadataClaim> {
    match store.get(key).await? {
        Some(record) => existing(record, initializer),
        None => Ok(SessionMetadataClaim::Orphaned),
    }
}

fn existing(
    record: MetadataRecord,
    initializer: &SessionInitializer,
) -> Result<SessionMetadataClaim> {
    record.metadata.validate_initializer(initializer)?;
    Ok(SessionMetadataClaim::Existing(record))
}
