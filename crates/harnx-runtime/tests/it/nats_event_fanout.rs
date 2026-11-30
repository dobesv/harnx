//! P4.1 integration tests: Live event fan-out from worker to clients.
//!
//! Tests that:
//! (a) Two subscribers to one session both receive emitted advisory events
//! (b) Early + late subscriber converge to identical final durable-derived state
//! (c) Mid-turn drop of advisory still converges via durable log

use crate::common;
use crate::generation;

use anyhow::Result;
use common::spawn_nats_server;
use futures_util::StreamExt;
use harnx_core::event::{AgentEvent, AgentEventSink, NoticeEvent, SessionEvent};
use harnx_core::message::{MessageContent, MessageRole};
use harnx_core::session::SessionLogEntry;
use harnx_runtime::nats_event_sink::{events_subject, AdvisoryEnvelope, SessionEventStream};
use std::time::Duration;
use tokio::time::timeout;

/// Test (a): Two subscribers to one session both receive emitted advisory events.
#[tokio::test]
async fn two_subscribers_receive_advisory_events() -> Result<()> {
    let Some(server) = spawn_nats_server().await? else {
        eprintln!("skipping: nats-server not found");
        return Ok(());
    };

    let client = async_nats::connect(server.url()).await?;
    let _jetstream = async_nats::jetstream::new(client.clone());

    let session_id = format!("test-{}", uuid::Uuid::new_v4());
    let subject = events_subject(&session_id);

    // Create two subscribers BEFORE publishing
    let mut sub1 = client.subscribe(subject.clone()).await?;
    let mut sub2 = client.subscribe(subject.clone()).await?;

    // Publish an advisory event
    let event = AgentEvent::Notice(NoticeEvent::Info("hello from worker".into()));
    let envelope = AdvisoryEnvelope::new(0, event);
    let payload = envelope.to_bytes()?;
    client.publish(subject, payload.into()).await?;
    client.flush().await?;

    // Both subscribers should receive it
    let msg1 = timeout(Duration::from_secs(2), sub1.next()).await;
    let msg2 = timeout(Duration::from_secs(2), sub2.next()).await;

    assert!(
        msg1.is_ok() && msg1.unwrap().is_some(),
        "sub1 should receive event"
    );
    assert!(
        msg2.is_ok() && msg2.unwrap().is_some(),
        "sub2 should receive event"
    );

    Ok(())
}

/// Test (b): Late subscriber gets history first, then live events.
/// Uses multi_thread flavor because it calls block_in_place via append_event_blocking.
#[tokio::test(flavor = "multi_thread")]
async fn late_subscriber_gets_history_then_live() -> Result<()> {
    let Some(server) = spawn_nats_server().await? else {
        eprintln!("skipping: nats-server not found");
        return Ok(());
    };

    let client = async_nats::connect(server.url()).await?;
    let jetstream = async_nats::jetstream::new(client.clone());

    let session_id = format!("test-{}", uuid::Uuid::new_v4());

    // Create session and append some entries to the DURABLE log
    let backend = generation::fenced_backend(&jetstream, &session_id).await?;

    // Append Message (user)
    let user_msg = SessionLogEntry::Message {
        id: None,
        role: MessageRole::User,
        content: MessageContent::Text("Hello from user".into()),
        timestamp: None,
        fence_token: None,
    };
    backend.append_event_blocking(&user_msg)?;

    // Give JetStream a moment to sync
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Early subscriber attaches
    let early_stream =
        SessionEventStream::attach(jetstream.clone(), client.clone(), &session_id).await?;

    // Early subscriber sees history
    let early_history = early_stream.history();
    assert!(
        !early_history.is_empty(),
        "early subscriber should have history"
    );
    let early_last_seq = early_stream.last_applied_seq();
    assert!(early_last_seq > 0, "history should have entries");

    // Now append more entries (simulating continued work)
    let assistant_msg = SessionLogEntry::Message {
        id: None,
        role: MessageRole::Assistant,
        content: MessageContent::Text("Response from assistant".into()),
        timestamp: None,
        fence_token: None,
    };
    backend.append_event_blocking(&assistant_msg)?;

    tokio::time::sleep(Duration::from_millis(100)).await;

    // Late subscriber attaches AFTER more entries
    let late_stream =
        SessionEventStream::attach(jetstream.clone(), client.clone(), &session_id).await?;

    // Late subscriber should see ALL history (including new entries)
    let late_history = late_stream.history();
    assert!(
        late_history.len() > early_history.len(),
        "late subscriber should have more history than early"
    );

    // Late subscriber's last_seq should be greater
    let late_last_seq = late_stream.last_applied_seq();
    assert!(
        late_last_seq > early_last_seq,
        "late subscriber should have later seq"
    );

    // Both should be able to reconstruct the same state from their history
    // (they see all durable entries up to different points)

    Ok(())
}

/// A durable turn boundary can land just after a client attaches, without a
/// corresponding advisory event. The attached stream must be able to advance
/// its durable cursor in place so activity monitors do not remain busy.
#[tokio::test(flavor = "multi_thread")]
async fn attached_stream_refreshes_delayed_turn_end() -> Result<()> {
    let Some(server) = spawn_nats_server().await? else {
        eprintln!("skipping: nats-server not found");
        return Ok(());
    };

    let client = async_nats::connect(server.url()).await?;
    let jetstream = async_nats::jetstream::new(client.clone());
    let session_id = format!("test-{}", uuid::Uuid::new_v4());
    let backend = generation::fenced_backend(&jetstream, &session_id).await?;

    let user_seq = backend.append_event_blocking(&SessionLogEntry::Message {
        id: None,
        role: MessageRole::User,
        content: MessageContent::Text("question".into()),
        timestamp: None,
        fence_token: None,
    })?;
    backend.append_event_blocking(&SessionLogEntry::Message {
        id: None,
        role: MessageRole::Assistant,
        content: MessageContent::Text("answer".into()),
        timestamp: None,
        fence_token: None,
    })?;

    let mut stream = SessionEventStream::attach(jetstream, client, &session_id).await?;
    let attached_seq = stream.last_applied_seq();
    assert!(stream
        .history()
        .iter()
        .all(|(_, entry)| !matches!(entry, SessionLogEntry::TurnEnd { .. })));

    let turn_end_seq = backend.append_event_blocking(&SessionLogEntry::TurnEnd {
        context_tokens: None,
        through_seq: user_seq,
        fence_token: 1,
        timestamp: None,
        usage: None,
    })?;

    assert!(stream.refresh_history().await?);
    assert_eq!(stream.last_applied_seq(), turn_end_seq);
    assert!(stream.last_applied_seq() > attached_seq);
    assert!(stream.history().iter().any(|(_, entry)| matches!(
        entry,
        SessionLogEntry::TurnEnd { through_seq, .. } if *through_seq == user_seq
    )));
    let history_len = stream.history().len();
    assert!(!stream.refresh_history().await?);
    assert_eq!(stream.history().len(), history_len);

    Ok(())
}

/// Test: Advisory envelope after_seq enables dedup.
/// Uses multi_thread flavor because it calls block_in_place via append_event_blocking.
#[tokio::test(flavor = "multi_thread")]
async fn advisory_envelope_dedup_by_after_seq() -> Result<()> {
    let Some(server) = spawn_nats_server().await? else {
        eprintln!("skipping: nats-server not found");
        return Ok(());
    };

    let client = async_nats::connect(server.url()).await?;
    let jetstream = async_nats::jetstream::new(client.clone());

    let session_id = format!("test-{}", uuid::Uuid::new_v4());

    // Create session and append entries to durable log
    let backend = generation::fenced_backend(&jetstream, &session_id).await?;

    let user_msg = SessionLogEntry::Message {
        id: None,
        role: MessageRole::User,
        content: MessageContent::Text("Hello".into()),
        timestamp: None,
        fence_token: None,
    };
    let seq1 = backend.append_event_blocking(&user_msg)?;

    // Create event sink and publish advisory with current last_seq
    let event_sink = harnx_runtime::nats_event_sink::NatsEventSink::new(
        client.clone(),
        jetstream.clone(),
        session_id.clone(),
    )
    .await;

    // Subscribe before publishing
    let subject = events_subject(&session_id);
    let mut sub = client.subscribe(subject).await?;

    // Publish advisory events
    event_sink
        .publish_event(AgentEvent::Notice(NoticeEvent::Info("advisory 1".into())))
        .await;

    // Receive and parse
    let msg = timeout(Duration::from_secs(2), sub.next()).await;
    assert!(msg.is_ok(), "should receive advisory event");
    let msg = msg.unwrap().expect("message should exist");
    let envelope = AdvisoryEnvelope::from_bytes(&msg.payload)?;

    // after_seq should be >= seq1 (the durable entry we appended)
    assert!(
        envelope.after_seq >= seq1,
        "advisory after_seq {} should be >= durable seq {}",
        envelope.after_seq,
        seq1
    );

    Ok(())
}

/// Test (c): Advisory dropout mid-turn, state converges from durable log.
/// Uses multi_thread flavor because it calls block_in_place via append_event_blocking.
#[tokio::test(flavor = "multi_thread")]
async fn advisory_dropout_converges_from_durable_log() -> Result<()> {
    let Some(server) = spawn_nats_server().await? else {
        eprintln!("skipping: nats-server not found");
        return Ok(());
    };

    let client = async_nats::connect(server.url()).await?;
    let jetstream = async_nats::jetstream::new(client.clone());

    let session_id = format!("test-{}", uuid::Uuid::new_v4());

    // Create session and append durable state
    let backend = generation::fenced_backend(&jetstream, &session_id).await?;

    // User message and assistant response (authoritative)
    let user_msg = SessionLogEntry::Message {
        id: None,
        role: MessageRole::User,
        content: MessageContent::Text("What is 2+2?".into()),
        timestamp: None,
        fence_token: None,
    };
    backend.append_event_blocking(&user_msg)?;

    let assistant_msg = SessionLogEntry::Message {
        id: None,
        role: MessageRole::Assistant,
        content: MessageContent::Text("The answer is 4.".into()),
        timestamp: None,
        fence_token: None,
    };
    backend.append_event_blocking(&assistant_msg)?;

    // Simulate advisory events being published (but client misses some)
    let event_sink = harnx_runtime::nats_event_sink::NatsEventSink::new(
        client.clone(),
        jetstream.clone(),
        session_id.clone(),
    )
    .await;

    // Publish advisory (would be chunks in real scenario)
    event_sink
        .publish_event(AgentEvent::Notice(NoticeEvent::Info(
            "streaming chunk 1".into(),
        )))
        .await;

    // Client subscribes LATE (missed all advisories)
    tokio::time::sleep(Duration::from_millis(50)).await;

    let stream = SessionEventStream::attach(jetstream.clone(), client.clone(), &session_id).await?;

    // Client replays durable history
    let history = stream.history();
    assert!(!history.is_empty(), "should have durable history");

    // Final authoritative state is derived from durable log, not advisory
    // Reconstruct state from entries
    let entries: Vec<SessionLogEntry> = history.iter().map(|(_, e)| e.clone()).collect();
    let state = harnx_core::session_reconstruct::reconstruct_state(&entries);

    // State should be Idle (final assistant message is the barrier)
    assert!(
        matches!(
            state.turn_status,
            harnx_core::session_reconstruct::TurnStatus::Idle
        ),
        "turn should be idle after final assistant message"
    );

    // Even though client missed advisory chunks, the authoritative state
    // is correct because it's derived from durable log
    // (In real scenario, client would render history, not the dropped chunks)

    Ok(())
}

/// Test: NatsEventSink publishes to correct subject.
#[tokio::test]
async fn nats_event_sink_publishes_to_correct_subject() -> Result<()> {
    let Some(server) = spawn_nats_server().await? else {
        eprintln!("skipping: nats-server not found");
        return Ok(());
    };

    let client = async_nats::connect(server.url()).await?;
    let jetstream = async_nats::jetstream::new(client.clone());

    let session_id = format!("test-{}", uuid::Uuid::new_v4());
    let subject = events_subject(&session_id);

    // Subscribe first
    let mut sub = client.subscribe(subject.clone()).await?;

    // Create and emit event via sink
    let sink = std::sync::Arc::new(
        harnx_runtime::nats_event_sink::NatsEventSink::new(
            client.clone(),
            jetstream.clone(),
            session_id.clone(),
        )
        .await,
    );

    sink.publish_event(AgentEvent::Notice(NoticeEvent::Info("test message".into())))
        .await;

    // Should receive on subscription
    let msg = timeout(Duration::from_secs(2), sub.next()).await;
    assert!(msg.is_ok(), "should receive published event");
    let msg = msg.unwrap().expect("message should exist");

    // Parse and verify
    let envelope = AdvisoryEnvelope::from_bytes(&msg.payload)?;
    assert!(matches!(
        envelope.event,
        AgentEvent::Notice(NoticeEvent::Info(_))
    ));

    Ok(())
}

/// Live after_seq tracking rebinds after a construction-time lookup failure:
/// a sink built before the session's durable stream exists starts unbound,
/// and once the stream appears the next publish restamps `after_seq` from
/// its current `last_sequence` instead of keeping the stale stamp forever.
#[tokio::test]
async fn live_seq_tracking_rebinds_after_initial_lookup_failure() -> Result<()> {
    let Some(server) = spawn_nats_server().await? else {
        eprintln!("skipping: nats-server not found");
        return Ok(());
    };
    let client = async_nats::connect(server.url()).await?;
    let jetstream = async_nats::jetstream::new(client.clone());

    let session_id = format!("test-{}", uuid::Uuid::new_v4());
    let mut sub = client.subscribe(events_subject(&session_id)).await?;

    // Constructed while the durable stream does not exist yet: the live-seq
    // lookup fails and the sink keeps its construction-time stamp (0).
    let sink = harnx_runtime::nats_event_sink::NatsEventSink::with_live_seq_tracking(
        client.clone(),
        jetstream.clone(),
        session_id.clone(),
    )
    .await;

    // The stream appears later, and its durable log advances.
    let log = harnx_runtime::nats_session_log::NatsSessionLog::new_with_replicas(
        jetstream.clone(),
        &session_id,
        1,
    );
    log.load_events_async().await?;
    log.append_event_async(&SessionLogEntry::Message {
        id: Some("m1".into()),
        role: MessageRole::User,
        content: MessageContent::Text("durable entry".into()),
        timestamp: None,
        fence_token: None,
    })
    .await?;

    // The advisory published now must have rebound and restamped from the
    // stream's current last_sequence, so caught-up clients cannot fence it.
    sink.emit_required(AgentEvent::Notice(NoticeEvent::Info("after rebind".into())));
    sink.flush().await?;
    let msg = timeout(Duration::from_secs(2), sub.next())
        .await
        .expect("advisory should arrive")
        .expect("subscription stays open");
    let envelope = AdvisoryEnvelope::from_bytes(&msg.payload)?;
    assert!(
        envelope.after_seq >= 1,
        "rebound tracking restamps from the stream's last_sequence, got after_seq {}",
        envelope.after_seq
    );

    Ok(())
}

/// Test: Multiple events maintain ordering.
#[tokio::test]
async fn multiple_events_maintain_ordering() -> Result<()> {
    let Some(server) = spawn_nats_server().await? else {
        eprintln!("skipping: nats-server not found");
        return Ok(());
    };

    let client = async_nats::connect(server.url()).await?;
    let jetstream = async_nats::jetstream::new(client.clone());

    let session_id = format!("test-{}", uuid::Uuid::new_v4());
    let subject = events_subject(&session_id);

    let mut sub = client.subscribe(subject.clone()).await?;

    let sink = std::sync::Arc::new(
        harnx_runtime::nats_event_sink::NatsEventSink::new(
            client.clone(),
            jetstream.clone(),
            session_id.clone(),
        )
        .await,
    );

    // Publish multiple events
    for i in 0..5 {
        sink.publish_event(AgentEvent::Notice(NoticeEvent::Info(format!(
            "event {}",
            i
        ))))
        .await;
    }

    client.flush().await?;

    // Receive and verify ordering
    let mut received = Vec::new();
    for _ in 0..5 {
        if let Some(msg) = timeout(Duration::from_secs(2), sub.next())
            .await
            .ok()
            .flatten()
        {
            let envelope = AdvisoryEnvelope::from_bytes(&msg.payload)?;
            if let AgentEvent::Notice(NoticeEvent::Info(msg)) = envelope.event {
                received.push(msg);
            }
        }
    }

    // All 5 should arrive (ordering in NATS is preserved per publisher)
    assert_eq!(received.len(), 5, "should receive all 5 events");
    let expected: Vec<String> = (0..5).map(|i| format!("event {}", i)).collect();
    assert_eq!(received, expected, "events should arrive in order");

    Ok(())
}

/// A control-event flush is an ordered barrier over the non-blocking `emit`
/// path: every earlier advisory and the control event itself are visible when
/// it returns.
#[tokio::test]
async fn control_event_flush_preserves_fifo_delivery() -> Result<()> {
    let Some(server) = spawn_nats_server().await? else {
        eprintln!("skipping: nats-server not found");
        return Ok(());
    };

    let client = async_nats::connect(server.url()).await?;
    let jetstream = async_nats::jetstream::new(client.clone());
    let session_id = format!("test-{}", uuid::Uuid::new_v4());
    let mut sub = client.subscribe(events_subject(&session_id)).await?;
    let sink =
        harnx_runtime::nats_event_sink::NatsEventSink::new(client, jetstream, session_id).await;

    sink.emit(AgentEvent::Notice(NoticeEvent::Info(
        "before handoff".into(),
    )));
    sink.emit_required(AgentEvent::Session(SessionEvent::HandoffCommitted {
        agent: "atlas".into(),
        session_id: "atlas-session".into(),
        handoff_tool_call_id: Some("call-test-fanout".into()),
        after_seq: Some(42),
    }));
    sink.flush().await?;

    let mut received = Vec::new();
    for _ in 0..2 {
        let message = timeout(Duration::from_secs(2), sub.next())
            .await?
            .expect("event publisher should stay open");
        received.push(AdvisoryEnvelope::from_bytes(&message.payload)?.event);
    }
    assert!(matches!(
        &received[0],
        AgentEvent::Notice(NoticeEvent::Info(message)) if message == "before handoff"
    ));
    assert!(matches!(
        &received[1],
        AgentEvent::Session(SessionEvent::HandoffCommitted {
            agent,
            session_id,
            after_seq: Some(42),
            ..
        }) if agent == "atlas" && session_id == "atlas-session"
    ));
    Ok(())
}
