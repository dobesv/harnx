use super::*;

fn calls() -> SessionLogEntry {
    entry(json!({"type":"tool_calls", "text":"", "calls":[{
        "id":"interactive", "name":"read", "arguments":{}
    }], "fence_token":1}))
}

fn request() -> SessionLogEntry {
    entry(json!({"type":"interaction_requested", "tool_round_seq":1,
        "tool_call_id":"interactive", "interaction_id":"confirm-local",
        "producer":"middleware", "step_path":[], "key":"confirm", "kind":"confirm",
        "payload":{"message":"Run this local tool?"}, "summary":"Run this local tool?",
        "chain_version":"v1", "checkpoint":"checkpoint", "fence_token":1
    }))
}

fn ready(pending: &[&str]) -> SessionLogEntry {
    entry(
        json!({"type":"suspension_ready", "tool_round_seq":1, "pending":pending, "fence_token":1}),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_actor_interaction_broadcast_emits_ready_then_explicit_clear() {
    let mut f = Fixture::new(&[calls()]).await;
    let subscription = f.actor.subscription().await;
    // No manifest means no pending-interaction update, not a premature clear.
    assert!(f
        .actor
        .observer
        .as_ref()
        .unwrap()
        .pending_event()
        .await
        .unwrap()
        .is_none());
    f.actor.broadcast_pending_interaction();
    f.append(request()).await;
    f.append(ready(&["confirm-local"])).await;
    f.actor.refresh_history_snapshot().await;
    f.actor.broadcast_pending_interaction();
    f.append(ready(&[])).await;
    f.actor.refresh_history_snapshot().await;
    f.actor.broadcast_pending_interaction();
    f.finish();
    let events = f.events(subscription, true).await;
    let pending: Vec<_> = events
        .iter()
        .filter(|event| event["name"] == "pending_interaction")
        .collect();
    assert_eq!(
        pending,
        [
            &json!({"type":"CUSTOM", "name":"pending_interaction", "value":{
                "interaction_id":"confirm-local", "request_seq":2, "tool_call_id":"interactive",
                "kind":"confirm", "message":"Run this local tool?", "pending_count":0
            }}),
            &json!({"type":"CUSTOM", "name":"pending_interaction", "value":null})
        ]
    );
    assert!(!events
        .iter()
        .any(|event| event["type"] == "MESSAGES_SNAPSHOT"));
    assert_eq!(events.last().unwrap()["type"], "RUN_FINISHED");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_local_interaction_read_error_does_not_clear_card_or_end_stream() {
    let mut f = Fixture::legacy(&[calls()]).await;
    let subscription = f.actor.subscription().await;
    let seq = f.append(request()).await;
    f.append(ready(&["confirm-local"])).await;
    f.actor.refresh_history_snapshot().await;
    let read = f.actor.observer.as_ref().unwrap().clone();
    assert!(read.pending_event().await.unwrap().is_some());
    f.actor.broadcast_pending_interaction();
    f.delete(seq).await;
    assert!(read.pending_event().await.is_err());
    f.actor
        .broadcast_tx
        .send(crate::ag_ui_sync::history_warning_event(
            "still alive after interaction error".into(),
        ))
        .unwrap();
    f.finish();
    let (stream, guard) = f.stream(subscription, true).await;
    let events = events(stream, guard).await;
    assert!(!events
        .iter()
        .any(|event| event["name"] == "pending_interaction"));
    assert!(events.iter().any(|event| event
        .to_string()
        .contains("still alive after interaction error")));
    assert_eq!(events.last().unwrap()["type"], "RUN_FINISHED");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_local_interaction_ticket_rejects_other_incarnation() {
    let f = Fixture::new(&[message()]).await;
    let other = other_observer(&f, &[calls(), request(), ready(&["confirm-local"])]).await;
    let subscription = f.actor.subscription().await;
    f.ticket(LocalEvent::Interaction(other));
    f.finish();
    let (stream, guard) = f.stream(subscription, true).await;
    let (events, error) = body_error(stream, guard).await;
    assert!(
        error.contains("Observer session incarnation changed"),
        "{error}"
    );
    assert!(!events
        .iter()
        .any(|event| event["name"] == "pending_interaction"));
    assert!(!events.iter().any(|event| event["type"] == "RUN_FINISHED"));
}
