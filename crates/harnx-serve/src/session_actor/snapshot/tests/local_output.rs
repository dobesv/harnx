use super::*;
use crate::{
    local_events::LocalEvent,
    serve_shutdown::{close_output_on_shutdown, ServeShutdown, StreamDrainConfig},
    session_actor_types::{SessionCommand, SubscribeResult},
    transcript_snapshot::SnapshotFeatures,
};
use http_body_util::BodyExt;

async fn subscribe(handle: &SessionHandle) -> SubscribeResult {
    let (reply, response) = tokio::sync::oneshot::channel();
    handle
        .tx
        .send(SessionCommand::Subscribe { reply })
        .await
        .unwrap();
    response.await.unwrap()
}

pub(super) fn response(
    output: crate::sse_output::OutputStream,
    guard: crate::ag_ui::SharedLiveStreamGuard,
) -> crate::AppResponse {
    let shutdown = ServeShutdown::new(
        StreamDrainConfig::new(Duration::from_millis(5), Duration::from_millis(5)).unwrap(),
    );
    crate::sse_output::response(
        close_output_on_shutdown(output, guard, shutdown, "thread", "run"),
        "thread",
        (),
    )
    .unwrap()
}

pub(super) async fn frames(response: crate::AppResponse) -> Vec<serde_json::Value> {
    let bytes = tokio::time::timeout(Duration::from_secs(10), response.into_body().collect())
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

pub(super) fn terminal() -> Event {
    serde_json::from_value(serde_json::json!({
        "type": "RUN_FINISHED", "threadId": uuid::Uuid::nil(), "runId": uuid::Uuid::nil()
    }))
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prompted_local_output_actual_broadcast_lag_replaces_from_source() {
    harnx_core::require_nextest();
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("plain", "Read compacted history.");
    let config = sandbox.config();
    let key = seed(&config, 6).await.expect("T4 requires real NATS");
    let registry = SessionRegistry::new(config);
    let handle = registry.get_or_spawn(key);
    let mut subscription = subscribe(&handle).await;
    assert!(subscription.log_entries.is_none());
    assert!(subscription.snapshot.messages.is_empty());
    let first = subscription.observer.as_ref().unwrap().clone();
    let second = subscribe(&handle).await;
    assert!(second.snapshot.messages.is_empty());
    assert!(second.log_entries.is_none());
    assert_eq!(
        first.replay.cut().identity(),
        second.observer.as_ref().unwrap().replay.cut().identity()
    );
    drop(second);
    let tx = LocalEventSender::channel(1);
    subscription.events = tx.subscribe();
    tx.send(crate::transcript_snapshot::compaction_event(None))
        .unwrap();
    tx.send(crate::transcript_snapshot::compaction_event(None))
        .unwrap();
    let (output, guard) = crate::ag_ui_local::build(
        handle,
        subscription,
        crate::ag_ui_local::LocalRun {
            prompted: true,
            watched_message: None,
            features: SnapshotFeatures::WITH_HISTORY_REASONING,
            run_id: "run".into(),
            thread_id: "thread".into(),
        },
    )
    .await
    .unwrap();
    let events = frames(response(output, guard)).await;
    let names: Vec<_> = events
        .iter()
        .map(|e| e["name"].as_str().or_else(|| e["type"].as_str()).unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "RUN_STARTED",
            "session_attach_boundary",
            "session_compaction",
            "MESSAGES_SNAPSHOT",
            "history_reasoning",
            "RUN_FINISHED"
        ]
    );
    assert_eq!(
        stable_messages(events[3]["messages"].clone()),
        stable_messages(serde_json::to_value(expected(6).messages).unwrap())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn paused_prompted_local_compaction_keeps_cut19_before_equal_stamp_live_output() {
    harnx_core::require_nextest();
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("plain", "Read compacted history.");
    let config = sandbox.config();
    let key = seed(&config, 23).await.expect("T4 requires real NATS");
    let registry = SessionRegistry::new(config.clone());
    let handle = registry.get_or_spawn(key.clone());
    let mut subscription = subscribe(&handle).await;
    let tx = LocalEventSender::channel(16);
    subscription.events = tx.subscribe();
    tx.output(LocalEvent::Compaction {
        key,
        config: Arc::new(ConfigLock::new(config)),
        through_seq: Some(19),
        completed: match completed() {
            AgentEvent::Session(event) => event,
            _ => unreachable!(),
        },
    });
    let scoped = tx.scoped();
    let _scope = scoped.advisory_scope(crate::local_events::AdvisoryStamp {
        after_seq: 19,
        live: Default::default(),
    });
    for delta in ["equal-first", "equal-second"] {
        scoped
            .send(
                serde_json::from_value(serde_json::json!({
                    "type":"TEXT_MESSAGE_CONTENT", "messageId":uuid::Uuid::nil(), "delta":delta
                }))
                .unwrap(),
            )
            .unwrap();
    }
    tx.send(terminal()).unwrap();
    let (output, guard) = crate::ag_ui_local::build(
        handle,
        subscription,
        crate::ag_ui_local::LocalRun {
            prompted: true,
            watched_message: None,
            features: SnapshotFeatures::default(),
            run_id: "run".into(),
            thread_id: "thread".into(),
        },
    )
    .await
    .unwrap();
    let response = response(output, guard);
    // Headers exist, but no HTTP body has been polled. Discovery already saw 23;
    // neither that discovery nor output backpressure may raise delivery fence 19.
    tokio::task::yield_now().await;
    let events = frames(response).await;
    let snapshot = events
        .iter()
        .position(|e| e["type"] == "MESSAGES_SNAPSHOT")
        .unwrap();
    assert_eq!(
        stable_messages(events[snapshot]["messages"].clone()),
        stable_messages(serde_json::to_value(expected(19).messages).unwrap())
    );
    let deltas: Vec<_> = events
        .iter()
        .enumerate()
        .filter(|(_, e)| e["type"] == "TEXT_MESSAGE_CONTENT")
        .map(|(index, e)| {
            assert!(index > snapshot);
            e["delta"].as_str().unwrap()
        })
        .collect();
    assert_eq!(deltas, ["equal-first", "equal-second"]);
    assert_eq!(
        events
            .iter()
            .filter(|e| e["type"] == "MESSAGES_SNAPSHOT")
            .count(),
        1
    );
    assert_eq!(events.last().unwrap()["type"], "RUN_FINISHED");
}

// The reference generates tool-round row IDs afresh; durable message IDs stay exact.
fn stable_messages(mut value: serde_json::Value) -> serde_json::Value {
    for row in value.as_array_mut().unwrap() {
        if row["role"] == "tool" || row.get("toolCalls").is_some() {
            row.as_object_mut().unwrap().remove("id");
        }
    }
    value
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lag_terminal_keeps_admitted_prompt_identity_when_a_later_prompt_fails() {
    let sandbox = TestConfigSandbox::new();
    sandbox.write_agent("plain", "Read history.");
    let config = sandbox.config();
    let key = seed(&config, 6).await.expect("T4 requires real NATS");
    let js = config.nats_jetstream(LOCAL_CLUSTER_KEY).await.unwrap();
    let log = harnx_runtime::nats_session_log::NatsSessionLog::new(js, key.storage_key());
    for (id, failed) in [("completed-non-uuid", false), ("failed-non-uuid", true)] {
        let seq = log
            .append_event_async(&harnx_core::session::SessionLogEntry::Message {
                id: Some(id.into()),
                role: harnx_core::message::MessageRole::User,
                content: harnx_core::message::MessageContent::Text("new input".into()),
                timestamp: None,
                fence_token: None,
            })
            .await
            .unwrap();
        let terminal = if failed {
            harnx_core::session::SessionLogEntry::Error {
                message: "later prompt failed".into(),
                fence_token: 1,
                timestamp: None,
            }
        } else {
            harnx_core::session::SessionLogEntry::TurnEnd {
                through_seq: seq,
                fence_token: 1,
                timestamp: None,
                usage: None,
                context_tokens: None,
            }
        };
        log.append_event_async(&terminal).await.unwrap();
    }
    let registry = SessionRegistry::new(config);
    let handle = registry.get_or_spawn(key);
    for (watched, expected) in [
        ("completed-non-uuid", "RUN_FINISHED"),
        ("failed-non-uuid", "RUN_ERROR"),
    ] {
        let mut subscription = subscribe(&handle).await;
        let tx = LocalEventSender::channel(1);
        subscription.events = tx.subscribe();
        for _ in 0..2 {
            tx.send(crate::transcript_snapshot::compaction_event(None))
                .unwrap();
        }
        let (output, guard) = crate::ag_ui_local::build(
            handle.clone(),
            subscription,
            crate::ag_ui_local::LocalRun {
                prompted: true,
                watched_message: Some(crate::ag_ui_sync::wire_message_id(watched).to_string()),
                features: SnapshotFeatures::default(),
                run_id: "run".into(),
                thread_id: "thread".into(),
            },
        )
        .await
        .unwrap();
        let events = frames(response(output, guard)).await;
        assert_eq!(events.last().unwrap()["type"], expected);
        assert_eq!(
            events
                .iter()
                .filter(|event| event["type"] == "MESSAGES_SNAPSHOT")
                .count(),
            1
        );
        if expected == "RUN_ERROR" {
            assert_eq!(events.last().unwrap()["message"], "later prompt failed");
        }
    }
}
