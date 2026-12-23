use anyhow::{Context, Result};
use std::future::Future;

use crate::nats_session_log::NatsSessionLog;
use crate::nats_session_metadata::{
    MetadataRecord, SessionInitializer, SessionMetadata, SessionMetadataStore,
};
use crate::session_log_layout::SessionLogLayout;
use crate::utils::session_name::make_cohort_record_legacy_if_own_stream;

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
/// unchanged. Broker failures are returned as errors, and so is a new session
/// whose agent name or ID can't form a `SessionRef`, or a new cohort session
/// for an agent whose name can't form a stream name.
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
    // Prompts and tool calls need a `SessionRef`, so a record it can't name
    // would be a session nobody can use. Existing records returned above.
    initializer
        .session_ref(session_id)
        .with_context(|| format!("cannot create session '{session_id}'"))?;
    let (initializer, orphaned) = claim_layout(store, &key, resolved, probe_transcript).await?;
    if orphaned {
        return orphaned_unless_recorded(store, &key, &initializer).await;
    }
    // Failed preparation or a lost create acknowledgement may race a
    // successful creator. All winners return through the same claim path.
    // The record found after a lost acknowledgement gets no check for a
    // stream of the key's own: it may be another creator's, already in use,
    // and making it legacy would orphan the entries in its cohort log.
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
    // the record, finds none, and creates the stream. Each side looks again
    // after its own write: `prepare_and_create` makes the record it just
    // wrote legacy when the stream exists by then, and the stream creator
    // reads the record after its create and, when it names a cohort
    // location, removes the stream if it is empty and tells its caller to
    // read the record again. The race stays open when the stream creator
    // runs v0.37.0, which makes no second read, after a lost acknowledgement
    // of the record write, for a message appended in the round trip between
    // the stream creator's lookup and its delete, and for a process that may
    // not delete streams; a process with no cached answer then reads the own
    // stream as the session's log. A key whose stream exists gets a legacy
    // session, under the legacy rules of the caller's probe, rather than a
    // refusal: reading a session that has no record yet creates an empty
    // stream of its own, and refusing would leave a name someone looked at
    // before creating it unusable until the sweep removes that stream. An
    // invocation's reservation does the same for a generated ID.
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
    let Some(revision) = store.create(&metadata).await? else {
        return Ok(None);
    };
    let created = make_cohort_record_legacy_if_own_stream(store, &metadata).await;
    Ok(Some(
        created.unwrap_or(MetadataRecord { metadata, revision }),
    ))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nats_session_log::{stream_name_for_session, subject_for_session};
    use crate::nats_session_metadata::session_log_location;

    /// A cohort claim whose preparation creates the key's own stream, with
    /// `message` published to it when given. The claim looks for that
    /// stream before preparation, and preparation is where a handle that may
    /// create it gets in first. Asserts the claim made a legacy session,
    /// whose log is that stream, and returns how many messages the stream
    /// holds afterwards; `None` without a `nats-server` binary.
    async fn claim_with_a_stream_created_while_preparing(
        message: Option<&str>,
    ) -> Result<Option<u64>> {
        harnx_core::require_nextest();
        let Some(server) = crate::nats_test_common::spawn_nats_server().await? else {
            return Ok(None);
        };
        let js = async_nats::jetstream::new(async_nats::connect(server.url()).await?);
        let store = SessionMetadataStore::ensure(&js, 1).await?;
        let initializer = SessionInitializer::named("alpha", Default::default());
        let id = "stream-while-preparing";
        let key = initializer.session_key(id);
        let log = NatsSessionLog::new(js.clone(), &key);

        let claim = create_or_read_metadata(
            &store,
            id,
            &initializer,
            log.own_stream_exists(),
            |prepared| async {
                js.create_stream(async_nats::jetstream::stream::Config {
                    name: stream_name_for_session(&key),
                    subjects: vec![subject_for_session(&key)],
                    ..Default::default()
                })
                .await?;
                if let Some(message) = message {
                    js.publish(subject_for_session(&key), message.to_owned().into())
                        .await?
                        .await?;
                }
                Ok(prepared)
            },
        )
        .await?;

        let SessionMetadataClaim::Created(record) = claim else {
            panic!("the claim did not create the record: {claim:?}");
        };
        assert_eq!(session_log_location(&record.metadata)?, None);
        let stored = store.get(&key).await?.expect("the claim's record");
        assert_eq!(stored.revision, record.revision);
        assert_eq!(session_log_location(&stored.metadata)?, None);
        let stream = js.get_stream(stream_name_for_session(&key)).await?;
        Ok(Some(stream.cached_info().state.messages))
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_empty_own_stream_created_while_preparing_makes_the_session_legacy() -> Result<()> {
        let Some(held) = claim_with_a_stream_created_while_preparing(None).await? else {
            return Ok(());
        };
        assert_eq!(held, 0);
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_own_stream_written_while_preparing_makes_the_session_legacy() -> Result<()> {
        let Some(held) = claim_with_a_stream_created_while_preparing(Some("first")).await? else {
            return Ok(());
        };
        assert_eq!(held, 1, "the message stays in the session's log");
        Ok(())
    }
}
