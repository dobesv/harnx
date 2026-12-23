use super::*;
use crate::test_support::TestConfigSandbox;
use harnx_core::{
    event::{AgentEvent, ContentBlock, ModelEvent},
    session::SessionLogEntry,
};
use harnx_runtime::{
    config::LOCAL_CLUSTER_KEY,
    nats_event_sink::{AdvisoryEnvelope, JetstreamContext},
    nats_session_log::NatsSessionLog,
    nats_session_metadata::SessionMetadata,
    session_log_layout::SessionLogLayout,
    SessionInitializer,
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::time::Duration;

struct Fixture {
    _sandbox: TestConfigSandbox,
    run: Arc<Run>,
    js: JetstreamContext,
    log: NatsSessionLog,
}

impl Fixture {
    async fn new() -> Self {
        Self::create(None).await
    }

    /// A session on the legacy layout, for tests that delete the session's
    /// own stream under an unchanged record.
    async fn legacy() -> Self {
        Self::create(Some(SessionLogLayout::Legacy)).await
    }

    async fn create(layout: Option<SessionLogLayout>) -> Self {
        harnx_core::require_nextest();
        // The sandbox must exist first so broker discovery and the test share one state dir.
        let sandbox = TestConfigSandbox::new();
        assert!(
            crate::test_support::ensure_test_nats().await,
            "T5 requires real NATS"
        );
        sandbox.write_agent("plain", "Read history.");
        let mut config = sandbox.config();
        config.use_agent_by_name("plain").unwrap();
        // qual:allow(dry, fragment) reason: "Independent broker fixtures keep session identity and configuration setup visible in each subsystem test."
        let js = config.nats_jetstream(LOCAL_CLUSTER_KEY).await.unwrap();
        let key = SessionKey::local("plain", "remote-bounded");
        let mut initializer = SessionInitializer::from_config(&config).unwrap();
        if let Some(layout) = layout {
            initializer = initializer.with_log_layout(layout).unwrap();
        }
        SessionMetadataStore::ensure(&js, 1)
            .await
            .unwrap()
            .create(&SessionMetadata::new(key.session(), initializer))
            .await
            .unwrap();
        let log = NatsSessionLog::new(js.clone(), key.storage_key()).with_replicas(1);
        let run = Arc::new(Run {
            config,
            key,
            run_id: uuid::Uuid::new_v4().to_string(),
            thread_id: uuid::Uuid::new_v4().to_string(),
            features: SnapshotFeatures::WITH_HISTORY_REASONING,
        });
        let fixture = Self {
            _sandbox: sandbox,
            run,
            js,
            log,
        };
        fixture.append(message("user", "A", "watched prompt")).await;
        fixture
    }

    async fn append(&self, row: SessionLogEntry) -> u64 {
        self.log.append_event_async(&row).await.unwrap()
    }

    async fn observer(&self) -> SessionObserver {
        let store = SessionMetadataStore::ensure(&self.js, 1).await.unwrap();
        let created = store
            .get(&self.run.key.storage_key())
            .await
            .unwrap()
            .unwrap()
            .metadata
            .created_at;
        SessionObserver::attach(self.js.clone(), &self.run.key.storage_key(), store, created)
            .await
            .unwrap()
    }

    async fn start(
        &self,
    ) -> (
        crate::AppResponse,
        Arc<Mutex<Delivery>>,
        queue::Credits,
        tokio::task::AbortHandle,
    ) {
        let observer = self.observer().await;
        let initial = Arc::new(
            LocalObserver::load_cut(
                None,
                &self.run.config,
                &self.run.key,
                observer.cut().clone(),
            )
            .await
            .unwrap(),
        );
        let live = observer.live_state().clone();
        let delivery = Arc::new(Mutex::new(Delivery::default()));
        let (tx, rx) = tokio::sync::mpsc::channel(queue::ENVELOPE_COUNT);
        let credits = queue::Credits::default();
        let arbiter = intake::spawn(intake::Intake {
            observer,
            replay: (*initial.replay).clone(),
            initial: initial.clone(),
            run: self.run.clone(),
            watched: 1,
            js: self.js.clone(),
            tx,
            credits: credits.clone(),
            delivery: delivery.clone(),
            live: live.clone(),
        });
        let abort = arbiter.abort_handle();
        let arbiter = intake::AbortOnDrop(Some(arbiter));
        let guard = Arc::new(Mutex::new(
            crate::ag_ui_lifecycle::LiveStreamGuard::default(),
        ));
        let delivery_guard = guard.clone();
        let run = self.run.clone();
        let delivery_copy = delivery.clone();
        let output = sse_output::produce(OutputBudget::default(), move |writer| async move {
            let _arbiter = arbiter;
            output::Output {
                writer,
                rx,
                initial,
                run,
                delivery: delivery_copy,
                live,
                guard: delivery_guard,
                already_settled: false,
            }
            .write()
            .await
        });
        let response = response(output, guard, &self.run);
        (response, delivery, credits, abort)
    }

    async fn publish(&self, after: u64, text: &str) {
        let envelope = AdvisoryEnvelope::new(
            after,
            AgentEvent::Model(ModelEvent::MessageChunk {
                blocks: vec![ContentBlock::Text(text.into())],
            }),
        );
        self.js
            .client()
            .publish(
                harnx_runtime::nats_event_sink::events_subject(&self.run.key.storage_key()),
                envelope.to_bytes().unwrap().into(),
            )
            .await
            .unwrap();
        self.js.client().flush().await.unwrap();
    }
}

fn message(role: &str, id: &str, text: &str) -> SessionLogEntry {
    serde_json::from_value(json!({"type":"message","role":role,"id":id,"content":text})).unwrap()
}
fn end(prompt: u64) -> SessionLogEntry {
    SessionLogEntry::TurnEnd {
        through_seq: prompt,
        context_tokens: None,
        usage: None,
        timestamp: None,
        fence_token: 1,
    }
}
async fn wait_for(mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while !condition() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}
async fn events(response: crate::AppResponse) -> Vec<Value> {
    let bytes = tokio::time::timeout(Duration::from_secs(30), response.into_body().collect())
        .await
        .unwrap()
        .unwrap()
        .to_bytes();
    std::str::from_utf8(&bytes)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|json| serde_json::from_str(json).unwrap())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_nats_byte_full_fifo_latches_physical_terminal_and_freezes_full_poll_cut() {
    let fixture = Fixture::new().await;
    let (response, delivery, credits, _) = fixture.start().await;
    for index in 0..300 {
        fixture
            .publish(1, &format!("A-{index}-{}", "x".repeat(8192)))
            .await;
    }
    wait_for(|| delivery.lock().unwrap().committed_ordinal > 0).await;
    wait_for(|| credits.used().0 > queue::ENVELOPE_BYTES - 16 * 1024).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(20), credits.acquire(16 * 1024))
            .await
            .is_err()
    );
    let queued_b = fixture
        .append(message("user", "B", "legitimate queued B prompt"))
        .await;
    let physical_t = fixture.append(end(1)).await;
    assert_ne!(physical_t, 1);
    let post_t = fixture
        .append(message("assistant", "post-T", "uniquely-tagged-post-T-row"))
        .await;
    fixture.publish(physical_t, "MUST-NOT-LEAK-B-AT-T").await;
    wait_for(|| delivery.lock().unwrap().settlement.is_some()).await;
    assert!(delivery.lock().unwrap().discovered_sequence >= post_t);
    let cutoff = delivery.lock().unwrap().settlement.clone().unwrap();
    assert_eq!(cutoff.physical_terminal, Some(physical_t));
    assert_eq!(
        delivery.lock().unwrap().delivered_sequence,
        0,
        "S must not advance D while writer paused"
    );
    assert!(cutoff.hydration.as_ref().unwrap().cut().upper_sequence() >= post_t);
    fixture
        .append(message("assistant", "later", "not-in-frozen-cut"))
        .await;
    fixture
        .publish(physical_t, "MUST-NOT-LEAK-B-AFTER-LATCH")
        .await;
    let events = events(response).await;
    assert_eq!(
        events
            .iter()
            .filter(|e| e["type"] == "RUN_FINISHED")
            .count(),
        1
    );
    let content = serde_json::to_string(&events).unwrap();
    assert!(!content.contains("MUST-NOT-LEAK"));
    let snapshot = events
        .iter()
        .rev()
        .find(|e| e["type"] == "MESSAGES_SNAPSHOT")
        .unwrap();
    let snapshot = snapshot.to_string();
    assert!(
        snapshot.contains("legitimate queued B prompt"),
        "{queued_b}"
    );
    assert!(snapshot.contains("uniquely-tagged-post-T-row"));
    assert!(!snapshot.contains("not-in-frozen-cut"));
    assert!(
        content.contains("A-0-"),
        "discovery cannot discard equal-D output below T"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_nats_oversized_envelope_is_exclusive_and_disconnect_cleans_intake() {
    let fixture = Fixture::new().await;
    let (response, delivery, credits, abort) = fixture.start().await;
    fixture
        .publish(1, &"z".repeat(queue::ENVELOPE_BYTES + 4096))
        .await;
    wait_for(|| delivery.lock().unwrap().committed_ordinal == 1).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(20), credits.acquire(1))
            .await
            .is_err()
    );
    drop(response);
    wait_for(|| abort.is_finished()).await;
    tokio::time::timeout(
        Duration::from_secs(2),
        credits.acquire(queue::ENVELOPE_BYTES),
    )
    .await
    .unwrap();
    assert_eq!(
        fixture
            .append(message(
                "assistant",
                "still-running",
                "worker continues after disconnect"
            ))
            .await,
        2
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_nats_cancel_retires_full_fifo_without_hydration() {
    let fixture = Fixture::new().await;
    let (response, delivery, _credits, _) = fixture.start().await;
    for _ in 0..300 {
        fixture.publish(1, &"cancelled-token".repeat(1024)).await;
    }
    wait_for(|| delivery.lock().unwrap().committed_ordinal > 0).await;
    fixture
        .append(SessionLogEntry::cancel_request(
            "cancel".into(),
            "client:test".into(),
        ))
        .await;
    wait_for(|| delivery.lock().unwrap().settlement.is_some()).await;
    assert!(delivery
        .lock()
        .unwrap()
        .settlement
        .as_ref()
        .unwrap()
        .hydration
        .is_none());
    let events = events(response).await;
    assert!(!events.iter().any(|e| e["type"] == "TEXT_MESSAGE_START"));
    assert_eq!(
        events
            .iter()
            .filter(|e| e["type"] == "RUN_FINISHED")
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| e["type"] == "MESSAGES_SNAPSHOT")
            .count(),
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn real_local_broadcast_lag_replaces_even_for_prompted_subscriber() {
    use crate::{
        local_events::{LocalEvent, LocalEventSender},
        session_actor_types::{SessionCommand, SessionHandle, SessionState, SubscribeResult},
    };
    let fixture = Fixture::new().await;
    let initial = Arc::new(
        LocalObserver::load(&fixture.run.config, &fixture.run.key, None)
            .await
            .unwrap(),
    );
    // Same capacity as production actor. Don't inject Lagged: overflow Tokio's
    // actual receiver while initial output is backpressured by this response.
    let broadcast = LocalEventSender::channel(64);
    let subscription = |read, events, state| SubscribeResult {
        observer_error: None,
        snapshot: Default::default(),
        history_warnings: vec![],
        state,
        events,
        observer: Some(read),
        log_entries: None,
        tokens_usage: None,
        session_base: None,
    };
    let first = subscription(initial, broadcast.subscribe(), SessionState::Pending);
    let (tx, mut commands) = tokio::sync::mpsc::channel(1);
    let (output, guard) = crate::ag_ui_local::build(
        SessionHandle { tx, actor_id: 1 },
        first,
        crate::ag_ui_local::LocalRun {
            prompted: true,
            watched_message: None,
            features: SnapshotFeatures::WITH_HISTORY_REASONING,
            run_id: fixture.run.run_id.clone(),
            thread_id: fixture.run.thread_id.clone(),
        },
    )
    .await
    .unwrap();
    fixture
        .append(message(
            "assistant",
            "lag-reply",
            "durable reply recovered after real lag",
        ))
        .await;
    fixture.append(end(1)).await;
    for index in 0..256 {
        broadcast.output(LocalEvent::Event(crate::ag_ui_sync::history_warning_event(
            format!("queued-{index}"),
        )));
    }
    let config = fixture.run.config.clone();
    let key = fixture.run.key.clone();
    let actor = tokio::spawn(async move {
        let Some(SessionCommand::Observe { reply }) = commands.recv().await else {
            panic!("real lag must request observation");
        };
        let read = Arc::new(LocalObserver::load(&config, &key, None).await.unwrap());
        reply
            .send(subscription(
                read,
                broadcast.subscribe(),
                SessionState::Idle,
            ))
            .unwrap_or_else(|_| panic!("lag observer disconnected"));
    });
    let stream = crate::serve_shutdown::close_output_on_shutdown(
        output,
        guard,
        Default::default(),
        &fixture.run.thread_id,
        &fixture.run.run_id,
    );
    let response = sse_output::response(stream, &fixture.run.thread_id, ()).unwrap();
    let events = events(response).await;
    tokio::time::timeout(Duration::from_secs(5), actor)
        .await
        .unwrap()
        .unwrap();
    let snapshots: Vec<_> = events
        .iter()
        .enumerate()
        .filter(|(_, event)| event["type"] == "MESSAGES_SNAPSHOT")
        .collect();
    assert_eq!(
        snapshots.len(),
        1,
        "prompted initial attach must remain delta-only"
    );
    assert!(snapshots[0]
        .1
        .to_string()
        .contains("durable reply recovered after real lag"));
    assert_eq!(events[snapshots[0].0 + 1]["name"], "history_reasoning");
    assert!(!events
        .iter()
        .any(|event| event["type"] == "TEXT_MESSAGE_CONTENT"));
    assert_eq!(
        events
            .iter()
            .filter(|event| event["type"] == "RUN_FINISHED")
            .count(),
        1
    );
}

#[tokio::test]
async fn remote_credit_count_bound_backpressures_without_spawning_sends() {
    let credits = queue::Credits::default();
    let mut held = Vec::new();
    for _ in 0..queue::ENVELOPE_COUNT {
        held.push(credits.acquire(1).await);
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(20), credits.acquire(1))
            .await
            .is_err()
    );
    drop(held.pop());
    let next = tokio::time::timeout(Duration::from_secs(1), credits.acquire(1))
        .await
        .unwrap();
    drop((held, next));
    tokio::time::timeout(
        Duration::from_secs(1),
        credits.acquire(queue::ENVELOPE_BYTES + 1),
    )
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_nats_compaction_cap6_tail23_orders_equal_stamp_after_companions() {
    let fixture = Fixture::new().await;
    let (response, delivery, _, _) = fixture.start().await;
    fixture
        .append(message("assistant", "old", "old transcript"))
        .await;
    assert_eq!(
        fixture
            .append(SessionLogEntry::Compress {
                prompt: "bounded-compaction-summary".into()
            })
            .await,
        3
    );
    fixture.append(message("user", "A", "watched prompt")).await;
    fixture
        .append(message(
            "assistant",
            "thought",
            "<think>\nkept thought\n</think>\nkept answer",
        ))
        .await;
    let cut = fixture
        .append(message("assistant", "cut-six", "cut-six-visible"))
        .await;
    assert_eq!(cut, 6);
    let envelope = AdvisoryEnvelope::new(
        cut,
        AgentEvent::Session(harnx_core::event::SessionEvent::CompactingCompleted {
            compaction_id: Some("cap-six".into()),
            outcome: harnx_core::session::CompactOutcome::Compacted,
        }),
    );
    publish_envelope(&fixture, envelope).await;
    wait_for(|| delivery.lock().unwrap().committed_ordinal == 1).await;
    for index in 7..=23 {
        assert_eq!(
            fixture
                .append(message(
                    "assistant",
                    &format!("later-{index}"),
                    "tail23-not-in-compaction"
                ))
                .await,
            index
        );
    }
    fixture.publish(6, "equal-stamp-after-compaction").await;
    wait_for(|| delivery.lock().unwrap().committed_ordinal == 2).await;
    fixture.append(end(4)).await;
    let (events, completed) = compaction_events(response, &delivery).await;
    assert_eq!(events[completed + 1]["name"], "session_compaction");
    assert_eq!(events[completed + 2]["type"], "MESSAGES_SNAPSHOT");
    let snapshot = events[completed + 2].to_string();
    assert!(snapshot.contains("cut-six-visible"));
    assert!(!snapshot.contains("tail23-not-in-compaction"));
    assert_eq!(events[completed + 3]["name"], "history_reasoning");
    assert!(events[completed + 3].to_string().contains("kept thought"));
    let equal = events
        .iter()
        .position(|event| event["delta"] == "equal-stamp-after-compaction")
        .unwrap();
    assert!(completed + 3 < equal);
    let final_snapshot = events
        .iter()
        .rev()
        .find(|event| event["type"] == "MESSAGES_SNAPSHOT")
        .unwrap();
    assert!(final_snapshot
        .to_string()
        .contains("tail23-not-in-compaction"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_nats_compaction_projection_failure_reuses_only_old_validated_cut() {
    let fixture = Fixture::new().await;
    let (response, delivery, _, _) = fixture.start().await;
    assert_eq!(fixture.append(SessionLogEntry::Unknown).await, 2);
    let envelope = AdvisoryEnvelope::new(
        2,
        AgentEvent::Session(harnx_core::event::SessionEvent::CompactingCompleted {
            compaction_id: Some("failed-refresh".into()),
            outcome: harnx_core::session::CompactOutcome::Compacted,
        }),
    );
    publish_envelope(&fixture, envelope).await;
    wait_for(|| delivery.lock().unwrap().committed_ordinal == 1).await;
    fixture
        .append(message(
            "assistant",
            "future",
            "new-tail-never-substitute-for-fallback",
        ))
        .await;
    fixture
        .append(SessionLogEntry::Error {
            message: "stop test".into(),
            fence_token: 1,
            timestamp: None,
        })
        .await;
    let (events, completed) = compaction_events(response, &delivery).await;
    assert_eq!(events[completed + 1]["name"], "session_compaction");
    assert_eq!(events[completed + 2]["type"], "MESSAGES_SNAPSHOT");
    assert!(events[completed + 2].to_string().contains("watched prompt"));
    assert!(!events[completed + 2]
        .to_string()
        .contains("new-tail-never-substitute-for-fallback"));
    assert_eq!(
        events
            .iter()
            .filter(|event| event["type"] == "RUN_ERROR")
            .count(),
        1
    );
    assert!(events.iter().any(|event| event["message"] == "stop test"));
}

async fn publish_envelope(fixture: &Fixture, envelope: AdvisoryEnvelope) {
    fixture
        .js
        .client()
        .publish(
            harnx_runtime::nats_event_sink::events_subject(&fixture.run.key.storage_key()),
            envelope.to_bytes().unwrap().into(),
        )
        .await
        .unwrap();
    fixture.js.client().flush().await.unwrap();
}

async fn compaction_events(
    response: crate::AppResponse,
    delivery: &Arc<Mutex<Delivery>>,
) -> (Vec<serde_json::Value>, usize) {
    wait_for(|| delivery.lock().unwrap().settlement.is_some()).await;
    let events = events(response).await;
    let completed = events
        .iter()
        .position(|event| event["name"] == "session_compacting_completed")
        .unwrap();
    (events, completed)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_interrupt_ignores_prior_turn_end_and_zero_watch() {
    let fixture = Fixture::new().await;
    let watched = fixture
        .append(message("user", "B", "queued second prompt"))
        .await;
    fixture.append(end(1)).await;
    let cancelled = fixture
        .append(SessionLogEntry::Cancel {
            requested_by: Some("manual".into()),
            timestamp: None,
            cancellation_id: None,
            fence_token: 0,
        })
        .await;
    let reader = fixture.observer().await.cut().durable_observer();
    let receipt = tokio::time::timeout(
        Duration::from_secs(5),
        poll::interrupt(reader.clone(), watched),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(receipt, (cancelled, None));
    assert!(
        tokio::time::timeout(Duration::from_millis(300), poll::interrupt(reader, 0))
            .await
            .is_err()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_completion_invalid_projection_fails_actual_body_without_empty_success() {
    let fixture = Fixture::new().await;
    let observer = fixture.observer().await;
    let initial = Arc::new(
        LocalObserver::load_cut(
            None,
            &fixture.run.config,
            &fixture.run.key,
            observer.cut().clone(),
        )
        .await
        .unwrap(),
    );
    fixture.append(SessionLogEntry::Unknown).await;
    fixture.append(end(1)).await;
    let final_cut = fixture.observer().await.cut().clone();
    let replay = Arc::new(
        harnx_runtime::observer_replay::ReplayPlan::discover(final_cut)
            .await
            .unwrap(),
    );
    let delivery = Arc::new(Mutex::new(Delivery {
        settlement: Some(Settlement {
            terminal: RemoteFollowTerminal::Finished,
            physical_terminal: Some(3),
            committed_ordinal: 0,
            hydration: Some(replay),
        }),
        ..Default::default()
    }));
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    drop(tx);
    let guard = Arc::new(Mutex::new(
        crate::ag_ui_lifecycle::LiveStreamGuard::default(),
    ));
    let run = fixture.run.clone();
    let delivery_guard = guard.clone();
    let output = sse_output::produce(OutputBudget::default(), move |writer| async move {
        output::Output {
            writer,
            rx,
            initial,
            run,
            delivery,
            live: observer.live_state().clone(),
            guard: delivery_guard,
            already_settled: true,
        }
        .write()
        .await
    });
    let mut body = response(output, guard, &fixture.run).into_body();
    let mut bytes = Vec::new();
    let mut failed = false;
    while let Some(frame) = body.frame().await {
        match frame {
            Ok(frame) => {
                if let Ok(data) = frame.into_data() {
                    bytes.extend_from_slice(&data);
                }
            }
            Err(_) => {
                failed = true;
                break;
            }
        }
    }
    assert!(failed, "invalid completion source must fail body");
    let text = String::from_utf8(bytes).unwrap();
    assert!(!text.contains("MESSAGES_SNAPSHOT"), "{text}");
    assert!(!text.contains("RUN_FINISHED"), "{text}");
}

fn response(
    output: sse_output::OutputStream,
    guard: SharedLiveStreamGuard,
    run: &Run,
) -> crate::AppResponse {
    let shutdown = crate::serve_shutdown::ServeShutdown::new(
        crate::serve_shutdown::StreamDrainConfig::new(
            Duration::from_millis(5),
            Duration::from_millis(5),
        )
        .unwrap(),
    );
    let stream = crate::serve_shutdown::close_output_on_shutdown(
        output,
        guard,
        shutdown,
        &run.thread_id,
        &run.run_id,
    );
    sse_output::response(stream, &run.thread_id, ()).unwrap()
}

async fn subscription(fixture: &Fixture) -> SubscribeResult {
    let read = LocalObserver::load(&fixture.run.config, &fixture.run.key, None)
        .await
        .unwrap();
    SubscribeResult {
        observer_error: None,
        snapshot: Default::default(),
        history_warnings: Vec::new(),
        state: crate::session_actor_types::SessionState::Idle,
        events: crate::local_events::LocalEventSender::channel(64).subscribe(),
        observer: Some(Arc::new(read)),
        log_entries: None,
        tokens_usage: None,
        session_base: None,
    }
}

async fn resolve(
    fixture: &Fixture,
    subscription: &SubscribeResult,
) -> Result<Option<(OutputStream, SharedLiveStreamGuard)>> {
    build(EventStreamParams {
        config: &fixture.run.config,
        key: &fixture.run.key,
        run_id: &fixture.run.run_id,
        thread_id: &fixture.run.thread_id,
        subscription,
        features: fixture.run.features,
        eligible: true,
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_settled_attach_rejects_projection_error_before_response() {
    let fixture = Fixture::new().await;
    let subscription = subscription(&fixture).await;
    fixture.append(SessionLogEntry::Unknown).await;
    fixture.append(end(1)).await;
    assert!(resolve(&fixture, &subscription).await.is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_attach_does_not_adopt_subscriptions_prompt_from_recreated_stream() {
    let fixture = Fixture::legacy().await;
    let subscription = subscription(&fixture).await;
    fixture
        .js
        .delete_stream(harnx_runtime::nats_session_log::stream_name_for_session(
            &fixture.run.key.storage_key(),
        ))
        .await
        .unwrap();
    NatsSessionLog::new(fixture.js.clone(), fixture.run.key.storage_key())
        .with_replicas(1)
        .append_event_async(&message("user", "recreated", "different incarnation"))
        .await
        .unwrap();
    let error = match resolve(&fixture, &subscription).await {
        Ok(_) => panic!("new stream must not inherit old watched prompt"),
        Err(error) => format!("{error:#}"),
    };
    assert!(error.contains("incarnation"), "{error}");
}

mod attach_reads;
mod coverage;
mod terminal_fallback;
