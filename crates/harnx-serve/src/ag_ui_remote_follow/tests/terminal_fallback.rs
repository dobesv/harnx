use super::*;
use harnx_runtime::nats_lease::{NatsLeaseAcquireParams, NatsLeaseConfig, NatsSessionLease};

async fn lease(fixture: &Fixture) -> NatsSessionLease {
    NatsSessionLease::acquire(NatsLeaseAcquireParams {
        jetstream: fixture.js.clone(),
        session_id: &fixture.run.key.storage_key(),
        worker_id: "remote-terminal-coverage".into(),
        generation: 1,
        config: NatsLeaseConfig {
            replicas: 1,
            ..Default::default()
        },
        session_metadata: None,
    })
    .await
    .unwrap()
    .expect("worker lease")
}

// Parse only complete SSE events, preserving partial HTTP chunks until their
// delimiter. EOF with an unfinished event must not look like successful output.
struct Reader {
    body: http_body_util::combinators::BoxBody<bytes::Bytes, std::io::Error>,
    pending: Vec<u8>,
    events: Vec<Value>,
}

impl Reader {
    fn new(response: crate::AppResponse) -> Self {
        Self {
            body: response.into_body(),
            pending: Vec::new(),
            events: Vec::new(),
        }
    }

    async fn next(&mut self) -> Option<Value> {
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(end) = self.pending.windows(2).position(|bytes| bytes == b"\n\n") {
                    let frame = self.pending.drain(..end + 2).collect::<Vec<_>>();
                    let frame = std::str::from_utf8(&frame).unwrap();
                    let data = frame
                        .lines()
                        .filter_map(|line| line.strip_prefix("data: "))
                        .collect::<Vec<_>>()
                        .join("\n");
                    if data.is_empty() {
                        continue;
                    }
                    let event = serde_json::from_str::<Value>(&data).unwrap();
                    self.events.push(event.clone());
                    return Some(event);
                }
                let Some(frame) = self.body.frame().await else {
                    assert!(
                        self.pending.is_empty(),
                        "unfinished SSE event: {:?}",
                        self.pending
                    );
                    return None;
                };
                if let Ok(data) = frame
                    .expect("fallible response body must complete cleanly")
                    .into_data()
                {
                    self.pending.extend_from_slice(&data);
                }
            }
        })
        .await
        .expect("remote SSE must make progress")
    }

    async fn through(&mut self, predicate: impl Fn(&Value) -> bool) {
        while let Some(event) = self.next().await {
            if predicate(&event) {
                return;
            }
        }
        panic!("EOF before expected event: {:?}", self.events);
    }

    async fn finish(mut self) -> Vec<Value> {
        while self.next().await.is_some() {}
        self.events
    }
}

fn assert_error(events: &[Value], fixture: &Fixture, message: &str) {
    let terminals = events
        .iter()
        .filter(|event| matches!(event["type"].as_str(), Some("RUN_FINISHED" | "RUN_ERROR")))
        .collect::<Vec<_>>();
    assert_eq!(terminals.len(), 1, "{events:?}");
    assert_eq!(terminals[0]["type"], "RUN_ERROR");
    assert_eq!(terminals[0]["message"], message);
    assert_eq!(terminals[0]["threadId"], fixture.run.thread_id);
    assert_eq!(terminals[0]["runId"], fixture.run.run_id);
    assert_eq!(events.last(), Some(terminals[0]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_nats_ordinary_worker_lease_loss_emits_worker_lost_error() {
    let fixture = Fixture::new().await;
    let worker = lease(&fixture).await;
    let initial = subscription(&fixture).await;
    assert!(initial.observer.as_ref().unwrap().worker_active);
    let (response, delivery, _, _) = fixture.start().await;
    let mut reader = Reader::new(response);
    reader
        .through(|event| event["name"] == "history_reasoning")
        .await;
    assert!(delivery.lock().unwrap().settlement.is_none());
    let lost_at = tokio::time::Instant::now();
    worker.release().await.unwrap();
    let events = reader.finish().await;
    // The remaining polls must still span the ordinary worker-loss window, not
    // the watchdog. The first absent poll can already be running at the
    // release: its tick came earlier, but it reads the log before the lease.
    // The interval that starts at that tick doesn't count.
    let elapsed = lost_at.elapsed();
    assert!(
        elapsed >= LEASE_POLL_INTERVAL * (LEASE_ABSENT_THRESHOLD as u32 - 2),
        "worker reported lost after {elapsed:?}"
    );
    let state = delivery.lock().unwrap();
    let settled = state.settlement.as_ref().unwrap();
    assert_eq!(
        settled.terminal,
        RemoteFollowTerminal::Error(WORKER_LOST_MESSAGE.into())
    );
    assert!(settled.physical_terminal.is_none());
    assert!(settled.hydration.is_none());
    assert_error(&events, &fixture, WORKER_LOST_MESSAGE);
    assert_eq!(
        events
            .iter()
            .filter(|event| event["type"] == "MESSAGES_SNAPSHOT")
            .count(),
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_nats_attach_after_durable_timeout_cancel_emits_timeout_error() {
    let fixture = Fixture::new().await;
    let worker = lease(&fixture).await;
    let subscribed = subscription(&fixture).await;
    let timeout = crate::test_support::timeout_terminal_message();
    let cancelled = fixture
        .append(SessionLogEntry::Cancel {
            requested_by: Some(timeout.clone()),
            timestamp: None,
            cancellation_id: None,
            fence_token: worker.fence_token(),
        })
        .await;
    let (output, guard) = resolve(&fixture, &subscribed)
        .await
        .unwrap()
        .expect("settled remote attach");
    let events = Reader::new(response(output, guard, &fixture.run))
        .finish()
        .await;
    assert_error(&events, &fixture, &timeout);
    assert!(harnx_runtime::parse_timeout_terminal(
        events.last().unwrap()["message"].as_str().unwrap()
    )
    .is_some());
    assert_eq!(events[1]["name"], "session_attach_boundary");
    assert_eq!(events[1]["value"]["attached_seq"], cancelled);
    assert_eq!(
        events
            .iter()
            .filter(|event| event["type"] == "MESSAGES_SNAPSHOT")
            .count(),
        1
    );
    worker.release().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_nats_active_attach_projection_failure_emits_default_warning_and_control() {
    let fixture = Fixture::new().await;
    let worker = lease(&fixture).await;
    fixture.append(SessionLogEntry::Unknown).await;
    fixture
        .append(SessionLogEntry::HitlApprovalRequested {
            tool_call_id: "pending-after-invalid-projection".into(),
            summary: "Approve despite invalid transcript".into(),
            fence_token: worker.fence_token(),
        })
        .await;
    let subscribed = subscription(&fixture).await;
    let read = subscribed.observer.as_ref().unwrap();
    assert!(read.worker_active);
    assert!(read.source().is_err());
    assert_eq!(read.pending_prompt_seq, Some(1));
    let expected_warning = read.warnings(fixture.run.key.session());
    let (output, guard) = resolve(&fixture, &subscribed)
        .await
        .unwrap()
        .expect("active remote attach");
    let mut reader = Reader::new(response(output, guard, &fixture.run));
    reader
        .through(|event| event["name"] == "hitl_pending_approval")
        .await;
    let events = &reader.events;
    assert_eq!(events[0]["type"], "RUN_STARTED");
    assert_eq!(events[1]["name"], "session_attach_boundary");
    assert_eq!(events[2]["name"], "session_compaction");
    assert_eq!(events[3]["type"], "MESSAGES_SNAPSHOT");
    assert_eq!(events[3]["messages"], json!([]));
    assert_eq!(events[4]["name"], "history_reasoning");
    assert_eq!(events[5]["name"], "session_history_warning");
    assert_eq!(events[5]["value"]["message"], expected_warning[0]);
    assert_eq!(events[6]["name"], "hitl_pending_approval");
    assert!(events[6]
        .to_string()
        .contains("pending-after-invalid-projection"));
    assert!(events[6]
        .to_string()
        .contains("Approve despite invalid transcript"));
    fixture
        .append(SessionLogEntry::Error {
            message: "stop active fallback test".into(),
            fence_token: worker.fence_token(),
            timestamp: None,
        })
        .await;
    let events = reader.finish().await;
    assert_error(&events, &fixture, "stop active fallback test");
    assert_eq!(
        events
            .iter()
            .filter(|event| event["type"] == "MESSAGES_SNAPSHOT")
            .count(),
        1
    );
    worker.release().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_nats_compaction_without_previous_source_finishes_completion_only_unit() {
    let fixture = Fixture::new().await;
    let worker = lease(&fixture).await;
    let through = fixture.append(SessionLogEntry::Unknown).await;
    let read = subscription(&fixture).await;
    assert!(read.observer.as_ref().unwrap().source().is_err());
    let (response, delivery, _, _) = fixture.start().await;
    let mut reader = Reader::new(response);
    reader
        .through(|event| event["name"] == "session_history_warning")
        .await;
    publish_envelope(
        &fixture,
        AdvisoryEnvelope::new(
            through,
            AgentEvent::Session(harnx_core::event::SessionEvent::CompactingCompleted {
                compaction_id: Some("no-previous-source".into()),
                outcome: harnx_core::session::CompactOutcome::Compacted,
            }),
        ),
    )
    .await;
    reader
        .through(|event| event["name"] == "session_compacting_completed")
        .await;
    let completed = reader.events.len() - 1;
    assert!(reader.events[completed]
        .to_string()
        .contains("no-previous-source"));
    assert_eq!(delivery.lock().unwrap().delivered_sequence, through);
    fixture
        .publish(through, "live-after-completion-only-unit")
        .await;
    reader
        .through(|event| event["delta"] == "live-after-completion-only-unit")
        .await;
    fixture
        .append(SessionLogEntry::Error {
            message: "stop completion-only test".into(),
            fence_token: worker.fence_token(),
            timestamp: None,
        })
        .await;
    let events = reader.finish().await;
    assert_eq!(events[completed + 1]["type"], "TEXT_MESSAGE_START");
    assert_eq!(events[completed + 2]["type"], "TEXT_MESSAGE_CONTENT");
    assert!(!events[completed + 1..].iter().any(|event| matches!(
        event["name"].as_str(),
        Some("session_compaction" | "history_reasoning")
    ) || event["type"] == "MESSAGES_SNAPSHOT"));
    assert_eq!(
        events
            .iter()
            .filter(|event| event["type"] == "MESSAGES_SNAPSHOT")
            .count(),
        1
    );
    assert_eq!(events[events.len() - 2]["type"], "TEXT_MESSAGE_END");
    assert_error(&events, &fixture, "stop completion-only test");
    worker.release().await.unwrap();
}
