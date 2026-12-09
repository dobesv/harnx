use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_local_failed_compaction_closes_completion_only_unit_and_keeps_stream_alive() {
    let f = Fixture::new(&[message()]).await;
    let subscription = f.actor.subscription().await;
    f.append(SessionLogEntry::Unknown).await;
    assert!(f.read().await.source().is_err());
    let AgentEvent::Session(completed) = super::super::completed() else {
        unreachable!()
    };
    f.ticket(LocalEvent::Compaction {
        key: f.key.clone(),
        config: Arc::new(ConfigLock::new(f.config.clone())),
        through_seq: Some(2),
        completed,
    });
    f.actor
        .broadcast_tx
        .send(crate::ag_ui_sync::history_warning_event(
            "after failed local compaction".into(),
        ))
        .unwrap();
    f.finish();
    let (stream, guard) = f.stream(subscription, true).await;
    let (stream, units) = capture_units(stream);
    let events = events(stream, guard).await;
    let completed = events
        .iter()
        .position(|event| event["name"] == "session_compacting_completed")
        .unwrap();
    assert_eq!(events[completed]["value"]["outcome"]["status"], "compacted");
    assert_eq!(events[completed]["value"]["compaction_id"], "keep-nothing");
    assert!(events[completed]["value"].get("compaction_seq").is_none());
    assert!(
        !events
            .iter()
            .any(|event| event["type"] == "MESSAGES_SNAPSHOT"
                || event["name"] == "session_compaction")
    );
    assert!(events[completed + 1]
        .to_string()
        .contains("after failed local compaction"));
    assert_eq!(events.last().unwrap()["type"], "RUN_FINISHED");
    let units = units.lock().unwrap();
    let completed_units: Vec<_> = units
        .iter()
        .map(|bytes| parse(bytes))
        .filter(|events| {
            events
                .iter()
                .any(|event| event["name"] == "session_compacting_completed")
        })
        .collect();
    assert_eq!(completed_units.len(), 1);
    assert_eq!(
        completed_units[0],
        vec![events[completed].clone()],
        "completion-only event must end its own SSE unit"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_promptless_local_projection_failure_hydrates_warning_control_and_finishes() {
    let f = Fixture::new(&[
        SessionLogEntry::Unknown,
        SessionLogEntry::HitlApprovalRequested {
            tool_call_id: "pending-local".into(),
            summary: "Allow local tool?".into(),
            fence_token: 1,
        },
    ])
    .await;
    assert!(f.actor.observer.as_ref().unwrap().source().is_err());
    let subscription = f.actor.subscription().await;
    assert!(matches!(
        subscription.state,
        SessionState::AwaitingApproval { .. }
    ));
    let (stream, guard) = f.stream(subscription, false).await;
    let (stream, units) = capture_units(stream);
    let events = events(stream, guard).await;
    let snapshots: Vec<_> = events
        .iter()
        .filter(|event| event["type"] == "MESSAGES_SNAPSHOT")
        .collect();
    assert_eq!(snapshots.len(), 1);
    assert_eq!(snapshots[0]["messages"], json!([]));
    let warning = events
        .iter()
        .position(|event| event["name"] == "session_history_warning")
        .unwrap();
    assert!(events[warning]
        .to_string()
        .contains("Failed to build session transcript"));
    let control = events
        .iter()
        .position(|event| event["name"] == "hitl_pending_approval")
        .unwrap();
    assert!(control > warning);
    assert_eq!(events[control]["value"]["tool_call_id"], "pending-local");
    assert_eq!(events[control]["value"]["summary"], "Allow local tool?");
    assert_eq!(events.last().unwrap()["type"], "RUN_FINISHED");
    let units = units.lock().unwrap();
    let hydration = units
        .iter()
        .map(|bytes| parse(bytes))
        .find(|events| {
            events
                .iter()
                .any(|event| event["type"] == "MESSAGES_SNAPSHOT")
        })
        .unwrap();
    assert!(hydration
        .iter()
        .any(|event| event["name"] == "session_history_warning"));
    assert!(hydration
        .iter()
        .any(|event| event["name"] == "hitl_pending_approval"));
    assert!(!hydration
        .iter()
        .any(|event| event["type"] == "RUN_FINISHED"));
}
