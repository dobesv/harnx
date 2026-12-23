use super::*;
use crate::{
    ag_ui_events::FirstRunState,
    ag_ui_lifecycle::LiveStreamGuard,
    ag_ui_local::LocalRun,
    local_events::{LocalEvent, LocalEventSender},
    session_actor_types::{SessionCommand, SessionHandle},
    sse_output::{self, OutputBudget, SseWriter},
    test_support::TestConfigSandbox,
    transcript_snapshot::SnapshotFeatures,
};
use futures_util::StreamExt;
use harnx_core::{message::MessageRole, session::SessionLogEntry};
use harnx_runtime::{config::LOCAL_CLUSTER_KEY, nats_session_log::NatsSessionLog};
use http_body_util::BodyExt;
use std::{sync::Mutex, time::Duration};

struct Fixture {
    _sandbox: TestConfigSandbox,
    config: crate::Config,
    key: SessionKey,
    log: NatsSessionLog,
}

impl Fixture {
    async fn new() -> Self {
        Self::create(false).await
    }

    /// A session on the legacy layout, for tests that delete the session's
    /// own stream under an unchanged record.
    async fn legacy() -> Self {
        Self::create(true).await
    }

    async fn create(legacy: bool) -> Self {
        harnx_core::require_nextest();
        // The sandbox must exist first so broker discovery and the test share one state dir.
        let sandbox = TestConfigSandbox::new();
        assert!(
            crate::test_support::ensure_test_nats().await,
            "R4 requires real NATS"
        );
        let key = SessionKey::local("plain", "local-lag-delivery");
        let (config, js) = if legacy {
            sandbox.write_agent("plain", "Read history.");
            let mut config = sandbox.config();
            config.use_agent_by_name("plain").unwrap();
            let js = crate::test_support::create_legacy_session(&config, "plain", key.session())
                .await
                .unwrap();
            (config, js)
        } else {
            crate::test_support::create_plain_nats_session(&sandbox, key.session()).await
        };
        let log = NatsSessionLog::new(js, key.storage_key()).with_replicas(1);
        log.append_event_async(&SessionLogEntry::Message {
            id: Some("initial".into()),
            role: MessageRole::User,
            content: harnx_core::message::MessageContent::Text("watched prompt".into()),
            timestamp: None,
            fence_token: None,
        })
        .await
        .unwrap();
        Self {
            _sandbox: sandbox,
            config,
            key,
            log,
        }
    }

    async fn read(&self) -> Arc<LocalObserver> {
        Arc::new(
            LocalObserver::load(&self.config, &self.key, None)
                .await
                .unwrap(),
        )
    }

    async fn failed_read(&self) -> Arc<LocalObserver> {
        // Production loader preserves replay failure as an unavailable source.
        self.log
            .append_event_async(&SessionLogEntry::Unknown)
            .await
            .unwrap();
        let read = self.read().await;
        assert!(read.source().is_err());
        read
    }
}

fn run() -> LocalRun {
    LocalRun {
        prompted: true,
        watched_message: None,
        features: SnapshotFeatures::WITH_HISTORY_REASONING,
        run_id: "lag-run".into(),
        thread_id: "lag-thread".into(),
    }
}

fn subscription(
    read: Arc<LocalObserver>,
    events: crate::local_events::LocalEventReceiver,
    state: SessionState,
) -> SubscribeResult {
    SubscribeResult {
        observer_error: None,
        snapshot: Default::default(),
        history_warnings: vec![],
        state,
        events,
        observer: Some(read),
        log_entries: None,
        tokens_usage: None,
        session_base: None,
    }
}

fn output(writer: SseWriter, previous: Arc<LocalObserver>) -> LocalOutput {
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    LocalOutput {
        handle: SessionHandle { tx, actor_id: 1 },
        writer,
        run: run(),
        delivered_seq: previous.replay.cut().retained_tail(),
        previous: Some(previous),
        watched_seq: None,
        state: FirstRunState::AwaitingStarted,
        projected_guard: LiveStreamGuard::default(),
        delivery_guard: Arc::new(Mutex::new(LiveStreamGuard::default())),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_nats_lag_failed_source_preserves_delivery_authority() {
    let fixture = Fixture::new().await;
    let previous = fixture.read().await;
    let read = fixture.failed_read().await;
    assert!(read.replay.cut().retained_tail() > previous.replay.cut().retained_tail());
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut stream = sse_output::produce(OutputBudget::default(), move |writer| async move {
        let mut output = output(writer, previous.clone());
        let old_seq = output.delivered_seq;
        let result = output
            .replace_after_lag(&mut subscription(
                read,
                LocalEventSender::channel(64).subscribe(),
                SessionState::Idle,
            ))
            .await;
        tx.send((
            result.is_err(),
            output.delivered_seq == old_seq,
            Arc::ptr_eq(output.previous.as_ref().unwrap(), &previous),
        ))
        .unwrap();
        result
    });
    // Drain through production writer so even a wrongly accepted replacement cannot hang.
    tokio::time::timeout(Duration::from_secs(30), async {
        while let Some(chunk) = stream.next().await {
            if let Ok(chunk) = chunk {
                if let Some(ack) = chunk.accepted {
                    let _ = ack.send(());
                }
            }
        }
    })
    .await
    .expect("the output must end");
    assert_eq!(
        rx.await.unwrap(),
        (true, true, true),
        "failed source must preserve D and previous"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_nats_lag_replacement_acknowledges_companions_before_advancing() {
    let fixture = Fixture::new().await;
    let previous = fixture.read().await;
    fixture
        .log
        .append_event_async(&SessionLogEntry::TurnEnd {
            through_seq: 1,
            context_tokens: None,
            usage: None,
            timestamp: None,
            fence_token: 1,
        })
        .await
        .unwrap();
    let read = fixture.read().await;
    let tail = read.replay.cut().retained_tail();
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    let mut stream = sse_output::produce(
        OutputBudget {
            chunk_bytes: 16 * 1024,
            queue_slots: 128,
        },
        move |writer| async move {
            let mut output = output(writer, previous);
            output
                .replace_after_lag(&mut subscription(
                    read.clone(),
                    LocalEventSender::channel(64).subscribe(),
                    SessionState::Idle,
                ))
                .await?;
            tx.send((
                output.delivered_seq,
                Arc::ptr_eq(output.previous.as_ref().unwrap(), &read),
            ))
            .unwrap();
            Ok(())
        },
    );
    let mut bytes = Vec::new();
    loop {
        let chunk = next_chunk(&mut stream).await.unwrap();
        bytes.extend_from_slice(&chunk.bytes);
        if let Some(ack) = chunk.accepted {
            ack.send(()).unwrap();
        }
        if chunk.unit_end {
            break;
        }
    }
    let frames = String::from_utf8(bytes).unwrap();
    assert!(frames.contains("MESSAGES_SNAPSHOT"));
    assert!(frames.contains("history_reasoning"));
    let barrier = next_chunk(&mut stream).await.unwrap();
    assert!(barrier.bytes.is_empty());
    assert!(matches!(
        rx.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    barrier
        .accepted
        .expect("barrier must acknowledge complete replacement unit")
        .send(())
        .unwrap();
    let replaced = tokio::time::timeout(Duration::from_secs(30), rx).await;
    assert_eq!(replaced.unwrap().unwrap(), (tail, true));
}

/// The output's next chunk, which must come within 30 seconds.
async fn next_chunk(
    stream: &mut sse_output::OutputStream,
) -> std::io::Result<sse_output::OutputChunk> {
    tokio::time::timeout(Duration::from_secs(30), stream.next())
        .await
        .expect("the output stalled")
        .expect("the output ended early")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn local_nats_real_broadcast_lag_failed_source_errors_committed_body() {
    let fixture = Fixture::new().await;
    let previous = fixture.read().await;
    let broadcast = LocalEventSender::channel(64);
    let first = subscription(previous, broadcast.subscribe(), SessionState::Pending);
    let (tx, mut commands) = tokio::sync::mpsc::channel(1);
    let (stream, guard) =
        crate::ag_ui_local::build(SessionHandle { tx, actor_id: 1 }, first, run())
            .await
            .unwrap();
    let failed = fixture.failed_read().await;
    // Overflow actual production-size receiver while initial HTTP output is stalled.
    for index in 0..256 {
        broadcast.output(LocalEvent::Event(crate::ag_ui_sync::history_warning_event(
            format!("queued-{index}"),
        )));
    }
    let actor = tokio::spawn(async move {
        let Some(SessionCommand::Observe { reply }) = commands.recv().await else {
            panic!("real broadcast lag must request observation")
        };
        reply
            .send(subscription(
                failed,
                broadcast.subscribe(),
                SessionState::Idle,
            ))
            .unwrap_or_else(|_| panic!("lag observer disconnected"));
    });
    let stream = crate::serve_shutdown::close_output_on_shutdown(
        stream,
        guard,
        Default::default(),
        "lag-thread",
        "lag-run",
    );
    let response = sse_output::response(stream, "lag-thread", ()).unwrap();
    assert_eq!(response.status(), http::StatusCode::OK);
    let mut body = response.into_body();
    let mut bytes = Vec::new();
    let error = tokio::time::timeout(Duration::from_secs(30), async {
        while let Some(frame) = body.frame().await {
            match frame {
                Ok(frame) => {
                    if let Ok(data) = frame.into_data() {
                        bytes.extend_from_slice(&data);
                    }
                }
                Err(error) => return Some(error.to_string()),
            }
        }
        None
    })
    .await
    .unwrap()
    .expect("failed lag source must fail committed body, not end cleanly");
    tokio::time::timeout(Duration::from_secs(30), actor)
        .await
        .unwrap()
        .unwrap();
    assert!(error.contains("lag recovery"), "{error}");
    assert!(
        error.contains("Failed to build session transcript"),
        "{error}"
    );
    let text = String::from_utf8(bytes).unwrap();
    assert!(text.contains("RUN_STARTED"));
    assert!(!text.contains("MESSAGES_SNAPSHOT"));
    assert!(!text.contains("RUN_FINISHED"));
}

mod coverage;
mod runtime_notes;
