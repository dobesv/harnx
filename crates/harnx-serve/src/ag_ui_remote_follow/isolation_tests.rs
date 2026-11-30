use super::*;
use crate::test_support::{seed_nats_session, NatsSessionSeed, TestConfigSandbox};
use harnx_core::{
    event::{AgentEvent, ContentBlock, ModelEvent},
    message::{Message, MessageContent, MessageRole},
    session::SessionLogEntry,
};
use harnx_runtime::config::LOCAL_CLUSTER_KEY;
use harnx_runtime::nats_session_log::NatsSessionLog;

struct Fixture {
    _sandbox: TestConfigSandbox,
    config: Config,
    jetstream: JetstreamContext,
    stream: SessionEventStream,
}

impl Fixture {
    async fn new() -> Self {
        let sandbox = TestConfigSandbox::new();
        sandbox.write_agent("plain", "You are plain.");
        let config = sandbox.config();
        assert!(
            seed_nats_session(
                &config,
                NatsSessionSeed {
                    agent: "plain",
                    session_id: "blocked-sse",
                    messages: &[Message {
                        id: Some("input".into()),
                        role: MessageRole::User,
                        content: MessageContent::Text("blocked stream".into()),
                        ..Default::default()
                    }],
                }
            )
            .await,
            "NATS required"
        );
        let jetstream = config.nats_jetstream(LOCAL_CLUSTER_KEY).await.unwrap();
        let client = config.nats_client(LOCAL_CLUSTER_KEY).await.unwrap();
        let stream = SessionEventStream::attach(jetstream.clone(), client, &storage_key())
            .await
            .unwrap();
        Self {
            _sandbox: sandbox,
            config,
            jetstream,
            stream,
        }
    }
}

/// Two claims about a reader that was already attached when the interrupt
/// landed. The stop watch has to stay pollable while a full output queue holds
/// the follower — nothing will ever drain that queue if the interrupt cannot
/// get through it — and the chunk waiting in that queue belongs to the turn the
/// `Cancel` stopped. Its sequence clears the reader's durable position, so the
/// fence is the only thing that can hold it back: the assertion reads through a
/// fork, which keeps the fence and drops this attachment's detachment.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accepted_stop_interrupts_a_backpressured_remote_output_queue() {
    assert_backpressured_interrupt(None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn timeout_interrupts_a_backpressured_remote_output_queue_with_error() {
    assert_backpressured_interrupt(Some(crate::test_support::timeout_terminal_message())).await;
}

async fn assert_backpressured_interrupt(timeout: Option<String>) {
    let fixture = Fixture::new().await;
    // The seeded prompt is the only user message: sequence 1 is this follow's.
    let interrupt_watch = RemoteInterruptWatch::bind(&fixture.jetstream, &storage_key(), 1);
    let live = fixture.stream.live_state().clone();
    let attached_seq = fixture.stream.last_applied_seq();
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    let probe = tx.clone();
    let task = tokio::spawn(remote_follow_task(FollowTaskParams {
        interrupt_watch,
        event_stream: fixture.stream,
        jetstream: fixture.jetstream.clone(),
        session_id: storage_key(),
        tx,
        through_seq: 1,
        claim_watchdog: None,
        session_base: None,
    }));
    let client = fixture.config.nats_client(LOCAL_CLUSTER_KEY).await.unwrap();
    let envelope = AdvisoryEnvelope::new(
        attached_seq,
        AgentEvent::Model(ModelEvent::MessageChunk {
            blocks: vec![ContentBlock::Text("queued delta".into())],
        }),
    );
    client
        .publish(
            harnx_runtime::nats_event_sink::events_subject(&storage_key()),
            envelope.to_bytes().unwrap().into(),
        )
        .await
        .unwrap();
    // Capacity is the phase seam: START is queued and CONTENT cannot fit. Do not
    // drain it to make cancellation progress. Timeouts only bound test failure.
    tokio::time::timeout(Duration::from_secs(3), async {
        while probe.capacity() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    NatsSessionLog::new(fixture.jetstream.clone(), storage_key())
        .append_event_async(&SessionLogEntry::cancel_request(
            "queue-stop".into(),
            timeout.clone().unwrap_or_else(|| "client:test".into()),
        ))
        .await
        .unwrap();
    let terminal = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    match (terminal, timeout) {
        (RemoteFollowTerminal::Finished, None) => {}
        (RemoteFollowTerminal::Error(message), Some(expected)) => assert_eq!(message, expected),
        _ => panic!("incorrect interrupt terminal"),
    }
    drop(probe);
    let frames: Vec<_> = event_frames(rx, live.clone(), attached_seq).collect().await;
    assert!(
        frames.is_empty(),
        "unseen lifecycle start cannot leave an orphan end"
    );
    assert!(
        !live.fork().should_render(&envelope, attached_seq),
        "the accepted Cancel fences the stopped turn's output for later readers too"
    );
}

fn storage_key() -> String {
    harnx_core::session_identity::session_key(Some("plain"), "blocked-sse")
}

async fn claim_test_lease(fixture: &Fixture) -> harnx_runtime::nats_lease::NatsSessionLease {
    harnx_runtime::nats_lease::NatsSessionLease::acquire(
        harnx_runtime::nats_lease::NatsLeaseAcquireParams {
            jetstream: fixture.jetstream.clone(),
            session_id: &storage_key(),
            worker_id: "cache-test-worker".into(),
            generation: 1,
            config: harnx_runtime::nats_lease::NatsLeaseConfig::default(),
            session_metadata: None,
        },
    )
    .await
    .unwrap()
    .expect("claim test lease")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cached_lease_bucket_observes_late_claim_release_and_recreation() {
    let fixture = Fixture::new().await;
    let mut poller = RemoteTurnPoller::new(fixture.jetstream.clone(), storage_key(), 1, None);
    assert!(!poller.lease_active().await.unwrap());
    assert!(
        poller.lease_bucket.is_none(),
        "missing bucket should be retried"
    );
    let first = claim_test_lease(&fixture).await;
    assert!(poller.lease_active().await.unwrap());
    assert!(poller.lease_bucket.is_some());
    first.release().await.unwrap();
    assert!(!poller.lease_active().await.unwrap());
    assert!(
        poller.lease_bucket.is_some(),
        "release must retain the cached handle"
    );
    fixture
        .jetstream
        .delete_key_value(&poller.lease_config.bucket)
        .await
        .unwrap();
    assert!(!poller.lease_active().await.unwrap());
    let replacement = claim_test_lease(&fixture).await;
    assert!(poller.lease_active().await.unwrap());
    replacement.release().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn durable_completion_wins_over_absent_lease() {
    let mut fixture = Fixture::new().await;
    let mut poller = RemoteTurnPoller::new(fixture.jetstream.clone(), storage_key(), 1, None);
    poller.lease_absent_count = LEASE_ABSENT_THRESHOLD - 1;
    NatsSessionLog::new(fixture.jetstream.clone(), storage_key())
        .append_event_async(&SessionLogEntry::TurnEnd {
            context_tokens: None,
            through_seq: 1,
            fence_token: 1,
            timestamp: None,
            usage: None,
        })
        .await
        .unwrap();
    assert_eq!(
        poller.poll(&mut fixture.stream).await.unwrap(),
        Some(RemoteFollowTerminal::Finished)
    );
    assert_eq!(
        poller.lease_absent_count,
        LEASE_ABSENT_THRESHOLD - 1,
        "terminal history must win before another absent-lease count"
    );
}
