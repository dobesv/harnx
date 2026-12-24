//! The NATS server behaviours the shared session-log streams depend on, pinned
//! against a real broker. Each incarnation of a session keeps its entries
//! under its own `slog.<date>.<label>.<storage key>.<incarnation>.*` prefix
//! of a shared stream, so an
//! append must be fenced on the newest message under that prefix rather than
//! on one subject, and a reader must walk the prefix without seeing its
//! neighbours. If the server ever stops doing what these tests expect, the
//! layout is no longer safe.

use crate::common;

use anyhow::{bail, Context as _, Result};
use async_nats::jetstream::{
    self,
    context::{PublishError, PublishErrorKind},
    message::PublishMessage,
    publish::PublishAck,
    stream::{Config, LastRawMessageErrorKind, Stream},
    ErrorCode,
};
use common::{spawn_nats_server, NatsServerHandle};
use harnx_core::require_nextest;
use harnx_test_bins::NatsServerHandle as ClusterServer;
use std::collections::BTreeMap;
use std::future::IntoFuture;
use std::time::Duration;

const STREAM: &str = "CONTRACT";

/// Widens the check made by `Nats-Expected-Last-Subject-Sequence` from the
/// published subject to every subject matching this filter. async-nats has no
/// typed builder for it.
const EXPECTED_LAST_SUBJECT_SEQUENCE_SUBJECT: &str = "Nats-Expected-Last-Subject-Sequence-Subject";

const K1_PREFIX: &str = "slog.d.a.k1.i1.*";

/// A fresh broker, a JetStream context on it and the contract stream, or
/// `None` when no nats-server is installed. Keep the handle: dropping it stops
/// the broker.
async fn contract_broker() -> Result<Option<(NatsServerHandle, jetstream::Context, Stream)>> {
    require_nextest();
    let Some(server) = spawn_nats_server().await? else {
        return Ok(None);
    };
    let jetstream = jetstream::new(async_nats::connect(server.url()).await?);
    let stream = create_contract_stream(&jetstream, 1).await?;
    Ok(Some((server, jetstream, stream)))
}

/// A three-server cluster, a JetStream context on its first server and the
/// contract stream with three replicas, the count production clusters use.
/// Every server can already route a publish to the stream.
async fn replicated_contract_broker(
) -> Result<Option<(Vec<ClusterServer>, jetstream::Context, Stream)>> {
    require_nextest();
    let Some(cluster) = harnx_test_bins::spawn_nats_cluster().await? else {
        return Ok(None);
    };
    let jetstream = jetstream::new(async_nats::connect(cluster[0].url()).await?);
    let stream = create_contract_stream(&jetstream, cluster.len()).await?;
    for server in &cluster {
        wait_until_publishes_reach_the_stream(server).await?;
    }
    Ok(Some((cluster, jetstream, stream)))
}

/// Wait until a publish through `server` reaches the contract stream.
///
/// The stream's leader answers the create request once it subscribes to the
/// stream's subjects, but the other servers learn of that subscription over
/// their routes, in their own time. Until one has, a publish through it finds
/// no stream. The probe expects another stream, so the leader refuses it and
/// stores nothing.
async fn wait_until_publishes_reach_the_stream(server: &ClusterServer) -> Result<()> {
    let jetstream = jetstream::new(async_nats::connect(server.url()).await?);
    let probes = async {
        loop {
            let probe = PublishMessage::build().expected_stream("ANOTHER_STREAM");
            match publish(&jetstream, "slog.d.a.probe.i1.1", probe).await {
                Err(error) if error.kind() == PublishErrorKind::StreamNotFound => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(error) => {
                    assert_eq!(
                        server_error_code(&error, "probe"),
                        ErrorCode::STREAM_NOT_MATCH
                    );
                    return Ok(());
                }
                Ok(ack) => bail!("the stream stored the probe: {ack:?}"),
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(60), probes)
        .await
        .with_context(|| format!("no publish through {} reached the stream", server.url()))?
}

async fn create_contract_stream(jetstream: &jetstream::Context, replicas: usize) -> Result<Stream> {
    jetstream
        .create_stream(Config {
            name: STREAM.to_string(),
            subjects: vec!["slog.d.a.*.*.*".to_string()],
            num_replicas: replicas,
            // As a cohort stream is created, so the filtered purge below is
            // pinned on a stream that refuses single-message deletion.
            deny_delete: true,
            ..Default::default()
        })
        .await
        .context("create the contract stream")
}

/// A publish that succeeds only when the newest message under `filter` has
/// stream sequence `expected` (0: no message under `filter`).
fn fenced(expected: u64, filter: &str) -> PublishMessage {
    PublishMessage::build()
        .payload("entry".into())
        .expected_last_subject_sequence(expected)
        .header(EXPECTED_LAST_SUBJECT_SEQUENCE_SUBJECT, filter)
}

async fn publish(
    jetstream: &jetstream::Context,
    subject: &str,
    message: PublishMessage,
) -> Result<PublishAck, PublishError> {
    jetstream
        .send_publish(subject.to_string(), message)
        .await?
        .await
}

/// A fenced publish whose expectation no longer holds must be refused with
/// the error a writer can recognise as "someone else moved the tail".
fn assert_wrong_last_sequence(result: Result<PublishAck, PublishError>, what: &str) {
    let error = match result {
        Ok(ack) if ack.duplicate => panic!(
            "{what}: stale fenced publish was answered as a duplicate of stream sequence {}: {ack:?}",
            ack.sequence
        ),
        Ok(ack) => panic!("{what}: stale fenced publish was accepted as {ack:?}"),
        Err(error) => error,
    };
    assert_eq!(
        server_error_code(&error, what),
        ErrorCode::STREAM_WRONG_LAST_SEQUENCE,
        "{what}: unexpected JetStream error code: {error}"
    );
    assert_eq!(
        error.kind(),
        PublishErrorKind::WrongLastSequence,
        "{what}: unexpected publish error kind: {error}"
    );
}

/// The JetStream error code a refused publish carries.
fn server_error_code(error: &PublishError, what: &str) -> ErrorCode {
    std::error::Error::source(error)
        .and_then(|source| source.downcast_ref::<jetstream::Error>())
        .unwrap_or_else(|| panic!("{what}: rejection carries no JetStream error: {error:?}"))
        .error_code()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wildcard_expected_sequence_fences_one_prefix() -> Result<()> {
    let Some((_server, jetstream, stream)) = contract_broker().await? else {
        return Ok(());
    };

    let s1 = publish(&jetstream, "slog.d.a.k1.i1.1", fenced(0, K1_PREFIX))
        .await
        .context("first entry of an empty prefix")?
        .sequence;
    publish(
        &jetstream,
        "slog.d.a.k1.i2.1",
        PublishMessage::build().payload("other incarnation".into()),
    )
    .await
    .context("another incarnation's entry")?;
    let s2 = publish(&jetstream, "slog.d.a.k1.i1.2", fenced(s1, K1_PREFIX))
        .await
        .context("another incarnation's entry must not move this prefix's tail")?
        .sequence;

    assert_wrong_last_sequence(
        publish(&jetstream, "slog.d.a.k1.i1.3", fenced(s1, K1_PREFIX)).await,
        "expectation one entry behind the tail",
    );
    assert_wrong_last_sequence(
        publish(&jetstream, "slog.d.a.k1.i1.1", fenced(0, K1_PREFIX)).await,
        "empty-prefix expectation on a non-empty prefix",
    );

    let purged = stream.purge().filter(K1_PREFIX).await?;
    assert_eq!(purged.purged, 2, "the filtered purge removes only k1.i1");

    assert_wrong_last_sequence(
        publish(&jetstream, "slog.d.a.k1.i1.3", fenced(s2, K1_PREFIX)).await,
        "expectation of the purged tail",
    );
    publish(&jetstream, "slog.d.a.k1.i1.1", fenced(0, K1_PREFIX))
        .await
        .context("a purged prefix is empty again")?;

    let survivor = stream
        .get_last_raw_message_by_subject("slog.d.a.k1.i2.1")
        .await
        .context("the purge must leave the other incarnation's entry")?;
    assert_eq!(survivor.payload.as_ref(), b"other incarnation");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn last_and_next_by_subject_accept_a_wildcard() -> Result<()> {
    let Some((_server, jetstream, stream)) = contract_broker().await? else {
        return Ok(());
    };

    for subject in [
        "slog.d.a.k1.i1.1",
        "slog.d.a.k2.i1.1",
        "slog.d.a.k1.i1.2",
        "slog.d.a.k2.i1.2",
        "slog.d.a.k1.i1.3",
    ] {
        publish(
            &jetstream,
            subject,
            PublishMessage::build().payload("entry".into()),
        )
        .await?;
    }

    let last = stream.get_last_raw_message_by_subject(K1_PREFIX).await?;
    assert_eq!(last.subject.as_str(), "slog.d.a.k1.i1.3");

    let mut walked = Vec::new();
    let mut cursor = 1;
    let end = loop {
        match stream
            .raw_message_builder()
            .sequence(cursor)
            .next_by_subject(K1_PREFIX)
            .send()
            .await
        {
            Ok(message) => {
                walked.push(message.subject.to_string());
                cursor = message.sequence + 1;
            }
            Err(error) => break error,
        }
    };
    assert_eq!(
        walked,
        ["slog.d.a.k1.i1.1", "slog.d.a.k1.i1.2", "slog.d.a.k1.i1.3"],
        "a wildcard walk visits only its own prefix, in order"
    );
    assert_eq!(end.kind(), LastRawMessageErrorKind::NoMessageFound);

    let empty = stream
        .get_last_raw_message_by_subject("slog.d.a.k3.i1.*")
        .await
        .expect_err("a prefix with no entries has no last message");
    assert_eq!(empty.kind(), LastRawMessageErrorKind::NoMessageFound);
    Ok(())
}

/// A writer whose ack was lost retries the identical publish, after its own
/// entry has moved the tail. This pins the single-replica order: the server
/// checks the expected sequence before it looks for a duplicate message id, so
/// the retry is refused. A replicated stream answers the same retry as a
/// duplicate instead (`a_retried_append_on_a_replicated_stream_is_a_duplicate`),
/// so a writer has to handle both answers, and on a refusal find its own entry
/// by the message id it stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retried_append_is_refused_and_its_entry_keeps_the_message_id() -> Result<()> {
    let Some((_server, jetstream, stream)) = contract_broker().await? else {
        return Ok(());
    };

    let message_id = "k1:i:m";
    let append = || fenced(0, K1_PREFIX).message_id(message_id);
    let first = publish(&jetstream, "slog.d.a.k1.i1.1", append()).await?;
    assert!(!first.duplicate);
    assert_wrong_last_sequence(
        publish(&jetstream, "slog.d.a.k1.i1.1", append()).await,
        "retried append with the same message id",
    );

    let stored = stream.get_last_raw_message_by_subject(K1_PREFIX).await?;
    assert_eq!(stored.sequence, first.sequence);
    assert_eq!(
        stored
            .headers
            .get(async_nats::header::NATS_MESSAGE_ID)
            .map(|value| value.as_str()),
        Some(message_id),
        "the stored entry must carry the id its writer can recognise"
    );
    assert_eq!(stream.get_info().await?.state.messages, 1);
    Ok(())
}

/// The replicated order of the same retry: the leader looks for the message
/// id before it checks the expected sequence, so the retry is acknowledged as
/// a duplicate of the stored entry and nothing new is stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retried_append_on_a_replicated_stream_is_a_duplicate() -> Result<()> {
    let Some((_cluster, jetstream, stream)) = replicated_contract_broker().await? else {
        return Ok(());
    };

    let append = || fenced(0, K1_PREFIX).message_id("k1:i:m");
    let first = publish(&jetstream, "slog.d.a.k1.i1.1", append())
        .await
        .context("a replicated stream stores the first append")?;
    assert!(!first.duplicate);
    let retried = publish(&jetstream, "slog.d.a.k1.i1.1", append())
        .await
        .context("a replicated stream answers the retry")?;
    assert!(retried.duplicate, "the retry was stored again: {retried:?}");
    assert_eq!(retried.sequence, first.sequence);
    assert_eq!(stream.get_info().await?.state.messages, 1);
    Ok(())
}

/// Fenced publishes racing for the same next entry on a replicated stream:
/// one wins, and every loser is refused with a code a writer recognises as a
/// moved tail. The leader answers 10071 once the winner is applied and 10164
/// ("wrong last sequence", no number) while the winner is proposed but not
/// yet applied; async-nats types only the first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn racing_fenced_publishes_on_a_replicated_stream_have_one_winner() -> Result<()> {
    let Some((cluster, _jetstream, stream)) = replicated_contract_broker().await? else {
        return Ok(());
    };
    const CONNECTIONS: usize = 6;
    const PUBLISHES_PER_CONNECTION: usize = 50;
    let mut connections = Vec::with_capacity(CONNECTIONS);
    for server in cluster.iter().cycle().take(CONNECTIONS) {
        connections.push(jetstream::new(async_nats::connect(server.url()).await?));
    }

    // Every publish is sent before any ack is awaited, so they overlap.
    let mut acks = Vec::with_capacity(CONNECTIONS * PUBLISHES_PER_CONNECTION);
    for _ in 0..PUBLISHES_PER_CONNECTION {
        for connection in &connections {
            acks.push(
                connection
                    .send_publish("slog.d.a.k1.i1.1".to_string(), fenced(0, K1_PREFIX))
                    .await?
                    .into_future(),
            );
        }
    }
    let mut accepted = Vec::new();
    let mut refusals = BTreeMap::new();
    for result in futures_util::future::join_all(acks).await {
        match result {
            Ok(ack) => accepted.push(ack),
            Err(error) => {
                *refusals
                    .entry(server_error_code(&error, "racing publish").0)
                    .or_insert(0) += 1
            }
        }
    }
    eprintln!("refusals by JetStream error code: {refusals:?}");

    assert_eq!(accepted.len(), 1, "{accepted:?}, refusals: {refusals:?}");
    let moved_tail = [
        ErrorCode::STREAM_WRONG_LAST_SEQUENCE.0,
        ErrorCode::STREAM_WRONG_LAST_SEQUENCE_CONSTANT.0,
    ];
    assert!(
        refusals.keys().all(|code| moved_tail.contains(code)),
        "a loser was refused with another code: {refusals:?}"
    );
    // Only this prefix is ever published to, so the stream's count is the
    // prefix's.
    assert_eq!(stream.get_info().await?.state.messages, 1);
    Ok(())
}
