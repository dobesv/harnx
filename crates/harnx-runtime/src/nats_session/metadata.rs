use anyhow::{Context, Result};
use async_nats::jetstream;
use std::future::Future;

use crate::nats_admin::stream_missing;
use crate::nats_session_log::{prefix_holds_entries, stream_name_for_session, NatsSessionLog};
use crate::nats_session_metadata::{
    session_log_location, MetadataRecord, SessionInitializer, SessionMetadata, SessionMetadataStore,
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
    /// session's own stream, or entries under the cohort prefix the new
    /// session would get.
    Orphaned,
    /// The metadata create collided, but a leader reread found no winner.
    Vanished,
}

/// Reserve metadata for an explicit local ID, or read the canonical record.
///
/// `store` selects the resolved cluster, and `initializer` supplies the resolved
/// agent and initial properties (including any trusted user identity stamps).
/// `session_id` is used as-is and must not be blank. The transcript is only
/// checked for existence: the session's own stream, even an empty one, or,
/// for a cohort session, entries under the prefix the new session would get.
/// Either without metadata blocks a claim. No transcript is created or
/// appended to, and an existing record and its activity are left unchanged.
/// Broker failures are returned as errors.
pub async fn create_or_read_session_metadata(
    store: &SessionMetadataStore,
    session_id: &str,
    initializer: &SessionInitializer,
) -> Result<SessionMetadataClaim> {
    anyhow::ensure!(
        !session_id.trim().is_empty(),
        "session ID must not be blank"
    );
    let key = initializer.session_key(session_id);
    create_or_read_metadata(
        store,
        session_id,
        initializer,
        transcript_exists(store.jetstream(), &key),
        |initializer| std::future::ready(Ok(initializer)),
    )
    .await
}

async fn transcript_exists(jetstream: &jetstream::Context, key: &str) -> Result<bool> {
    let name = stream_name_for_session(key);
    match jetstream.get_stream(&name).await {
        Ok(_) => Ok(true),
        Err(error) if stream_missing(&error.kind()) => Ok(false),
        Err(error) => {
            Err(error).with_context(|| format!("failed to inspect session stream '{name}'"))
        }
    }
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
    // A cohort claim does not use this probe: its own stream existing at
    // all blocks it.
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
/// A cohort claim ignores this probe and checks only for the session's own
/// stream, as [`create_or_read_metadata`] does for every caller.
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
    let key = initializer.session_key(session_id);
    let probe = async {
        let name = stream_name_for_session(&key);
        match store.jetstream().get_stream(&name).await {
            Ok(stream) => Ok(stream.cached_info().state.messages > 0),
            Err(error) if stream_missing(&error.kind()) => Ok(false),
            Err(error) => {
                Err(error).with_context(|| format!("failed to inspect session stream '{name}'"))
            }
        }
    };
    Box::pin(create_or_read_metadata(
        store,
        session_id,
        initializer,
        probe,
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
    let orphaned = match initializer.log_layout() {
        // A legacy claim looks for a transcript with the caller's probe and
        // nothing else.
        SessionLogLayout::Legacy => probe_transcript.await?,
        // A cohort session never has a stream of its own: every operation
        // that looks at the session's own stream first would take it for a
        // legacy one. So that stream existing, even empty, blocks the claim
        // whatever the caller's probe asks.
        SessionLogLayout::Cohort => transcript_exists(store.jetstream(), &key).await?,
    };
    if orphaned {
        return orphaned_unless_recorded(store, &key, initializer).await;
    }
    // Failed preparation or a lost create acknowledgement may race a
    // successful creator. All winners return through the same claim path.
    let failure = match prepare_and_create(store, session_id, initializer, prepare).await {
        Ok(Creation::Created(record)) => return Ok(SessionMetadataClaim::Created(*record)),
        Ok(Creation::OverEntries) => {
            return orphaned_unless_recorded(store, &key, initializer).await;
        }
        Ok(Creation::Lost) => None,
        Err(error) => Some(error),
    };
    let Some(winner) = store.get(&key).await? else {
        return match failure {
            Some(error) => Err(error),
            None => Ok(SessionMetadataClaim::Vanished),
        };
    };
    existing(winner, initializer)
}

/// What became of the record a claim tried to create.
enum Creation {
    Created(Box<MetadataRecord>),
    /// Entries already sit under the cohort prefix the record names, so it
    /// was not created.
    OverEntries,
    /// Another creator's record was there first.
    Lost,
}

async fn prepare_and_create<F, Fut>(
    store: &SessionMetadataStore,
    session_id: &str,
    initializer: &SessionInitializer,
    prepare: F,
) -> Result<Creation>
where
    F: FnOnce(SessionInitializer) -> Fut,
    Fut: Future<Output = Result<SessionInitializer>>,
{
    let prepared = prepare(initializer.clone()).await?;
    // The probe before this was chosen for the layout the caller asked for,
    // so preparation must not swap it for the other one.
    anyhow::ensure!(
        prepared.log_layout() == initializer.log_layout(),
        "preparing session '{session_id}' changed its log layout"
    );
    let metadata = SessionMetadata::new(session_id, prepared);
    // A cohort session created again on the same day gets the prefix it had
    // before, so entries left there without a record would become this
    // session's. The prefix is probed as this record carries it: no record
    // names it yet, so the log layer could not resolve it. A legacy record
    // carries no location and makes no request here.
    if let Some(location) = session_log_location(&metadata)? {
        if prefix_holds_entries(store.jetstream(), &location).await? {
            return Ok(Creation::OverEntries);
        }
    }
    Ok(match store.create(&metadata).await? {
        Some(revision) => Creation::Created(Box::new(MetadataRecord { metadata, revision })),
        None => Creation::Lost,
    })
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
