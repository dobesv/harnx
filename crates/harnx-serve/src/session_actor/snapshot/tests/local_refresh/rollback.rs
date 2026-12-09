use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_local_stale_advisory_after_compaction_rolls_back_lifecycle_before_live_content() {
    let f = Fixture::new(&[message()]).await;
    let subscription = f.actor.subscription().await;
    let AgentEvent::Session(completed) = super::super::completed() else {
        unreachable!()
    };
    f.ticket(LocalEvent::Compaction {
        key: f.key.clone(),
        config: Arc::new(ConfigLock::new(f.config.clone())),
        through_seq: Some(1),
        completed,
    });
    let id = uuid::Uuid::new_v4();
    for (after_seq, event) in [
        (
            0,
            json!({"type":"TEXT_MESSAGE_START", "messageId":id, "role":"assistant"}),
        ),
        (
            1,
            json!({"type":"TEXT_MESSAGE_CONTENT", "messageId":id, "delta":"eligible after stale start"}),
        ),
    ] {
        f.ticket(LocalEvent::Advisory {
            event: serde_json::from_value(event).unwrap(),
            stamp: crate::local_events::AdvisoryStamp {
                after_seq,
                live: Default::default(),
            },
        });
    }
    f.finish();
    let (stream, guard) = f.stream(subscription, true).await;
    let events = events(stream, guard).await;
    let snapshot = events
        .iter()
        .position(|event| event["type"] == "MESSAGES_SNAPSHOT")
        .unwrap();
    let live: Vec<_> = events[snapshot + 1..]
        .iter()
        .filter(|event| event["type"] != "CUSTOM")
        .collect();
    assert_eq!(
        live.iter()
            .map(|event| event["type"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "TEXT_MESSAGE_START",
            "TEXT_MESSAGE_CONTENT",
            "TEXT_MESSAGE_END",
            "RUN_FINISHED"
        ]
    );
    assert_eq!(live[0]["messageId"], id.to_string());
    assert_eq!(live[1]["delta"], "eligible after stale start");
    assert_eq!(live[2]["messageId"], id.to_string());
    assert_eq!(
        events
            .iter()
            .filter(|event| event["type"] == "TEXT_MESSAGE_START")
            .count(),
        1,
        "stale start must be dropped; eligible content must synthesize its own start"
    );
}
