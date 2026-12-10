//! Session deletion must purge the no-TTL interaction checkpoint bucket: a
//! deleted session cannot leave private result snapshots or tool args behind,
//! while other sessions' records survive the purge.
//!
//! The orphan sweeps' entry into the cascade leaves a key that has a live
//! record untouched.
use super::*;
use crate::interaction_checkpoint::{
    records::{self, AttemptStart, DispatchIntent, DispatchKind},
    round_start_key, round_started,
    store::CheckpointStore,
    RoundStart, ROUND_START_BUCKET,
};
use crate::nats_session_metadata::{SessionInitializer, SessionMetadata};
use crate::nats_worker::tests::{spawn_test_nats, TestNatsServer};
use anyhow::{Context, Result};
use async_nats::jetstream::{kv, stream};
use harnx_core::tool::ToolCall;
use serde_json::json;

/// Seed what a live middleware round leaves in the bucket for an unfinished
/// call: the round-start ownership proof, one attempt with a dispatch intent,
/// and a chunked private result snapshot with its retained-byte reservation.
/// Suspended, failed and cancelled rounds all persist records with exactly
/// this shape under the session prefix.
// qual:test_helper
async fn seed_unfinished_round(
    store: &CheckpointStore,
    session: &str,
    round: u64,
    call: &str,
) -> Result<()> {
    store
        .start_round(&RoundStart {
            version: 1,
            session_storage_key: session.into(),
            tool_round_seq: round,
            fence_token: 1,
        })
        .await?;
    let prefix = records::call_prefix(session, round, call);
    store
        .put(
            &prefix,
            "attempts.a1.start",
            &AttemptStart {
                version: 1,
                session_storage_key: session.into(),
                tool_round_seq: round,
                tool_call_id: call.into(),
                attempt_id: "a1".into(),
                chain_version: "chain".into(),
                checkpoint: None,
                fence_token: 1,
            },
        )
        .await?;
    store
        .put(
            &prefix,
            "attempts.a1.dispatches.p1.intent",
            &DispatchIntent {
                version: 1,
                attempt_id: "a1".into(),
                physical_invocation_id: "p1".into(),
                kind: DispatchKind::CallTool,
                step_path: vec![],
                call: ToolCall::new(
                    "bash".into(),
                    json!({"command": "true"}),
                    Some(call.into()),
                    None,
                ),
                fence_token: 1,
            },
        )
        .await?;
    // Large enough for the chunked path, so the purge must also clear chunk
    // keys and the per-call retained-byte reservation.
    store
        .put(
            &prefix,
            "attempts.a1.dispatches.p1.snapshot",
            &json!({"result": "x".repeat(300_000)}),
        )
        .await?;
    Ok(())
}

/// Seed `doomed` with one unfinished round per `(round, end_state)` pair and
/// `survivor` with one, on a broker the test must keep alive until the end:
/// `TestNatsServer` kills it and the `TempDir` deletes its store directory
/// when either is dropped.
// qual:test_helper
async fn seeded_sessions(
    doomed: &str,
    survivor: &str,
    doomed_rounds: &[(u64, &str)],
    survivor_round: u64,
    survivor_call: &str,
) -> Result<
    Option<(
        async_nats::jetstream::Context,
        CheckpointStore,
        TestNatsServer,
        tempfile::TempDir,
    )>,
> {
    let Some((url, server, directory)) = spawn_test_nats().await else {
        return Ok(None);
    };
    let js = async_nats::jetstream::new(async_nats::connect(url).await?);
    let store = CheckpointStore::ensure(&js, 1).await?;
    for (round, call) in doomed_rounds {
        seed_unfinished_round(&store, doomed, *round, call).await?;
    }
    seed_unfinished_round(&store, survivor, survivor_round, survivor_call).await?;
    Ok(Some((js, store, server, directory)))
}

// qual:test_helper
async fn session_keys(store: &CheckpointStore, session: &str) -> Result<Vec<String>> {
    store
        .keys(&format!("{}>", records::session_prefix(session)))
        .await
}

#[tokio::test]
async fn session_delete_purges_that_sessions_checkpoint_records_only() -> Result<()> {
    // One round per end state a deleted session can leave behind: suspended,
    // failed and cancelled.
    let Some((js, store, _server, _directory)) = seeded_sessions(
        "oracle/doomed",
        "oracle/survivor",
        &[(3, "suspended"), (4, "failed"), (5, "cancelled")],
        1,
        "suspended",
    )
    .await?
    else {
        return Ok(());
    };

    delete_session_state(&js, None, "oracle/doomed", StreamDeletion::First).await?;

    let leftover = session_keys(&store, "oracle/doomed").await?;
    assert!(
        leftover.is_empty(),
        "deleted session keeps checkpoint records: {leftover:?}"
    );
    assert!(!round_started(&js, "oracle/doomed", 3).await?);
    let survivor_keys = session_keys(&store, "oracle/survivor").await?;
    assert!(
        !survivor_keys.is_empty(),
        "another session's checkpoint records must survive the deletion"
    );
    assert!(round_started(&js, "oracle/survivor", 1).await?);
    Ok(())
}

#[tokio::test]
async fn session_delete_succeeds_without_checkpoint_bucket_and_creates_none() -> Result<()> {
    let Some((url, _server, _directory)) = spawn_test_nats().await else {
        return Ok(());
    };
    let js = async_nats::jetstream::new(async_nats::connect(url).await?);
    // Fresh server, so the bucket doesn't exist and nothing created it.
    delete_session_state(&js, None, "oracle/never-existed", StreamDeletion::First)
        .await
        .context("deletion must tolerate an absent checkpoint bucket")?;
    let error = js
        .get_stream(format!("KV_{ROUND_START_BUCKET}"))
        .await
        .expect_err("deletion must not create the checkpoint bucket");
    assert!(
        stream_missing(&error.kind()),
        "unexpected error creating/finding the bucket: {error}"
    );
    Ok(())
}

#[tokio::test]
async fn session_delete_completes_and_retries_after_partial_checkpoint_purge() -> Result<()> {
    let Some((js, store, _server, _directory)) = seeded_sessions(
        "oracle/half-purged",
        "oracle/survivor",
        &[(3, "suspended"), (4, "cancelled")],
        1,
        "failed",
    )
    .await?
    else {
        return Ok(());
    };
    // A purge that failed part way leaves some keys already gone; the retry
    // must tolerate them and finish the rest.
    js.get_key_value(ROUND_START_BUCKET)
        .await
        .context("open checkpoint bucket for the partial purge")?
        .purge(&round_start_key("oracle/half-purged", 3))
        .await
        .context("simulate the already-purged key")?;

    delete_session_state(&js, None, "oracle/half-purged", StreamDeletion::First).await?;

    let leftover = session_keys(&store, "oracle/half-purged").await?;
    assert!(
        leftover.is_empty(),
        "retry left records behind: {leftover:?}"
    );
    assert!(!session_keys(&store, "oracle/survivor").await?.is_empty());
    // A fully purged deletion stays a succeeding no-op.
    delete_session_state(&js, None, "oracle/half-purged", StreamDeletion::First).await?;
    assert!(session_keys(&store, "oracle/half-purged").await?.is_empty());
    Ok(())
}

/// A session key with its own `SESSION_` stream holding one message and a
/// session lease, on a broker the fixture keeps alive until it is dropped.
struct OrphanFixture {
    js: async_nats::jetstream::Context,
    store: SessionMetadataStore,
    leases: kv::Store,
    metadata: SessionMetadata,
    key: String,
    stream_name: String,
    _server: TestNatsServer,
    _directory: tempfile::TempDir,
}

impl OrphanFixture {
    // qual:test_helper
    async fn start() -> Result<Option<Self>> {
        let Some((url, server, directory)) = spawn_test_nats().await else {
            return Ok(None);
        };
        let js = async_nats::jetstream::new(async_nats::connect(url).await?);
        let metadata = SessionMetadata::new(
            "orphan-cascade",
            SessionInitializer::named("oracle", Default::default()),
        );
        let key = metadata.storage_key();
        let stream_name = stream_name_for_session(&key);
        js.create_stream(stream::Config {
            name: stream_name.clone(),
            subjects: vec![format!("sessions.{key}.>")],
            ..Default::default()
        })
        .await?;
        js.publish(format!("sessions.{key}.1"), "entry".into())
            .await?
            .await?;
        let store = SessionMetadataStore::ensure(&js, 1).await?;
        let leases =
            crate::nats_lease::ensure_lease_bucket(&js, &NatsLeaseConfig::default()).await?;
        leases.put(Self::lease_key(&key), "held".into()).await?;
        Ok(Some(Self {
            js,
            store,
            leases,
            metadata,
            key,
            stream_name,
            _server: server,
            _directory: directory,
        }))
    }

    fn lease_key(key: &str) -> String {
        NatsLeaseConfig::default().key_for_session(key)
    }

    // qual:test_helper
    async fn create_record(&self) -> Result<u64> {
        self.store
            .create(&self.metadata)
            .await?
            .context("the record is new")
    }

    /// The revision of the session's live record, `None` when it has none.
    // qual:test_helper
    async fn record_revision(&self) -> Result<Option<u64>> {
        Ok(self
            .store
            .get(&self.key)
            .await?
            .map(|record| record.revision))
    }

    // qual:test_helper
    async fn delete(&self) -> Result<Option<SessionDeleteResult>> {
        delete_orphan_session_state(&self.js, Some(self.leases.clone()), &self.key).await
    }

    /// The messages in the session's own stream, `None` when it is gone.
    // qual:test_helper
    async fn stream_messages(&self) -> Result<Option<u64>> {
        match self.js.get_stream(&self.stream_name).await {
            Ok(mut stream) => Ok(Some(stream.info().await?.state.messages)),
            Err(error) if stream_missing(&error.kind()) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    // qual:test_helper
    async fn lease_live(&self) -> Result<bool> {
        let entry = self.leases.entry(Self::lease_key(&self.key)).await?;
        Ok(entry.is_some_and(|entry| entry.operation == Operation::Put))
    }
}

#[tokio::test]
async fn the_orphan_cascade_leaves_a_session_that_has_a_record() -> Result<()> {
    let Some(fixture) = OrphanFixture::start().await? else {
        return Ok(());
    };
    let revision = fixture.create_record().await?;

    assert_eq!(fixture.delete().await?, None);

    assert_eq!(fixture.record_revision().await?, Some(revision));
    assert_eq!(fixture.stream_messages().await?, Some(1));
    assert!(fixture.lease_live().await?, "the session lease is kept");
    Ok(())
}

/// The A2A fence would refuse this session for its unresolved context; the
/// entry stops at the record before it asks.
#[tokio::test]
async fn the_orphan_cascade_takes_no_fence_for_a_session_that_has_a_record() -> Result<()> {
    let Some(fixture) = OrphanFixture::start().await? else {
        return Ok(());
    };
    fixture.create_record().await?;
    let context_key = format!("sessions/{}/a2a/context", fixture.key);
    let context_revision = fixture
        .store
        .kv_store()
        .put(
            &context_key,
            serde_json::to_vec(&json!({"state": {"active": {"stop_confirmed": false}}}))?.into(),
        )
        .await?;

    assert_eq!(fixture.delete().await?, None);

    let context = fixture
        .store
        .leader_entry(&context_key)
        .await?
        .context("context")?;
    assert_eq!(context.revision, context_revision);
    assert_eq!(context.operation, Operation::Put);
    Ok(())
}

#[tokio::test]
async fn the_orphan_cascade_deletes_a_session_with_no_record() -> Result<()> {
    let Some(fixture) = OrphanFixture::start().await? else {
        return Ok(());
    };

    let deleted = fixture
        .delete()
        .await?
        .context("a key with no record is deleted")?;

    assert!(deleted.stream_deleted);
    assert!(deleted.lease_deleted);
    assert_eq!(deleted.canonical_metadata, CanonicalMetadataPurge::Absent);
    assert_eq!(fixture.stream_messages().await?, None);
    assert!(!fixture.lease_live().await?);
    Ok(())
}
