use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_actor_attachment_broadcast_reaches_production_local_output() {
    let mut f = Fixture::new(&[message()]).await;
    let subscription = f.actor.subscription().await;
    f.append(image_message()).await;
    // Exercise actor emission, not legacy ticket conversion or a manually mapped event.
    f.actor.broadcast_attachment_metadata().await;
    f.finish();
    let events = f.events(subscription, true).await;
    let attachments: Vec<_> = events
        .iter()
        .filter(|event| event["name"] == "message_attachments")
        .collect();
    assert_eq!(
        attachments,
        [&json!({
            "type":"CUSTOM", "name":"message_attachments", "value":{
                "messageId":crate::ag_ui_sync::wire_message_id("local-image"),
                "attachments":[{"partIndex":1,"cid":"cid:media:local-image","kind":"image"}]
            }
        })]
    );
    assert!(!events
        .iter()
        .any(|event| event["type"] == "MESSAGES_SNAPSHOT"));
    assert_eq!(events.last().unwrap()["type"], "RUN_FINISHED");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_local_attachment_ticket_rejects_other_incarnation_before_emission() {
    let f = Fixture::new(&[message()]).await;
    let other = other_observer(&f, &[image_message()]).await;
    let subscription = f.actor.subscription().await;
    f.ticket(LocalEvent::Attachments(other));
    f.finish();
    let (stream, guard) = f.stream(subscription, true).await;
    let (events, error) = body_error(stream, guard).await;
    assert!(
        error.contains("Observer session incarnation changed"),
        "{error}"
    );
    assert!(events.iter().any(|event| event["type"] == "RUN_STARTED"));
    assert!(!events
        .iter()
        .any(|event| event["name"] == "message_attachments"));
    assert!(!events.iter().any(|event| event["type"] == "RUN_FINISHED"));
}
