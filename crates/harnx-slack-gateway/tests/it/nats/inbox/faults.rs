// SPDX-License-Identifier: MIT OR Apache-2.0

//! Replicas that die, lose a thread or lose the consumer.

use super::support::{event, open_inbox, quick, until, Broker, Handler, Replica};
use async_nats::jetstream;
use futures_util::StreamExt;
use harnx_slack_gateway::inbox::{Handled, InboxTimings, CONSUMER, STREAM};
use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

const LEASE_KEY: &str = "sessions/slack-D1-1700000000.000001/slack-events/lock";

/// The first call never ends, all others are done at once.
fn stuck_once() -> std::sync::Arc<Handler> {
    let calls = AtomicUsize::new(0);
    Handler::new(move |_| {
        let stuck = calls.fetch_add(1, Ordering::SeqCst) == 0;
        async move {
            if stuck {
                std::future::pending::<()>().await;
            }
            Handled::Done
        }
    })
}

/// Its own runtime stands for the process: when it goes, nothing gets to say goodbye.
#[tokio::test]
async fn an_event_is_handled_again_after_its_worker_dies() {
    let Some(broker) = Broker::start().await else {
        return;
    };
    let timings = InboxTimings {
        ack_wait: Duration::from_secs(2),
        lease: Duration::from_secs(2),
        ..quick()
    };
    let inbox = broker.inbox(timings.clone()).await;
    inbox.save(&event(1, "E1")).await.unwrap();
    inbox.save(&event(1, "E2")).await.unwrap();

    let dying = tokio::runtime::Runtime::new().unwrap();
    let stuck = stuck_once();
    dying.spawn({
        let (url, timings, stuck) = (broker.server.url().to_owned(), timings, stuck.clone());
        async move {
            let inbox = open_inbox(&url, timings).await;
            Replica::start(inbox, stuck).stop_never().await;
        }
    });
    stuck.wait_for(1).await;
    dying.shutdown_background();

    let handler = Handler::instant();
    let replica = Replica::start(inbox, handler.clone());
    broker.wait_until_empty().await;
    assert_eq!(stuck.seen(), ["E1"]);
    assert_eq!(handler.seen(), ["E1", "E2"]);
    replica.stop().await;
}

/// Another replica may have the thread by then, so this one must stop even in the middle.
#[tokio::test]
async fn a_lost_lease_ends_the_handling_and_keeps_the_event() {
    let Some(broker) = Broker::start().await else {
        return;
    };
    let timings = InboxTimings {
        lease: Duration::from_secs(3),
        ..quick()
    };
    let inbox = broker.inbox(timings).await;
    inbox.save(&event(1, "E1")).await.unwrap();
    let handler = stuck_once();
    let replica = Replica::start(inbox, handler.clone());
    handler.wait_for(1).await;

    let leases = broker.js.get_key_value("harnx_leases").await.unwrap();
    leases.purge(LEASE_KEY).await.unwrap();

    broker.wait_until_empty().await;
    assert_eq!(handler.seen(), ["E1", "E1"]);
    replica.stop().await;
}

#[tokio::test]
async fn a_long_handling_is_not_delivered_again() {
    let Some(broker) = Broker::start().await else {
        return;
    };
    let handler = Handler::new(|_| async {
        tokio::time::sleep(Duration::from_secs(5)).await;
        Handled::Done
    });
    let timings = InboxTimings {
        ack_wait: Duration::from_secs(2),
        ..quick()
    };
    let inbox = broker.inbox(timings).await;
    inbox.save(&event(1, "E1")).await.unwrap();
    let replica = Replica::start(inbox, handler.clone());
    broker.wait_until_empty().await;
    replica.stop().await;

    assert_eq!(handler.seen(), ["E1"]);
    let consumer: jetstream::consumer::PullConsumer = broker
        .js
        .get_consumer_from_stream(CONSUMER, STREAM)
        .await
        .unwrap();
    let deliveries = consumer.cached_info().delivered.consumer_sequence;
    assert_eq!(deliveries, 1);
}

#[tokio::test]
async fn a_handler_that_panics_does_not_block_its_thread() {
    let Some(broker) = Broker::start().await else {
        return;
    };
    let calls = AtomicUsize::new(0);
    let handler = Handler::new(move |_| {
        let first = calls.fetch_add(1, Ordering::SeqCst) == 0;
        async move {
            assert!(!first, "panicking on purpose");
            Handled::Done
        }
    });
    let inbox = broker.inbox(quick()).await;
    inbox.save(&event(1, "E1")).await.unwrap();
    let replica = Replica::start(inbox, handler.clone());
    broker.wait_until_empty().await;
    assert_eq!(handler.seen(), ["E1", "E1"]);
    replica.stop().await;
}

#[tokio::test]
async fn a_lost_consumer_or_stream_is_made_again() {
    let Some(broker) = Broker::start().await else {
        return;
    };
    let inbox = broker.inbox(quick()).await;
    let handler = Handler::instant();
    let replica = Replica::start(inbox.clone(), handler.clone());
    inbox.save(&event(1, "E1")).await.unwrap();
    handler.wait_for(1).await;

    let deleted = broker.js.delete_consumer_from_stream(CONSUMER, STREAM);
    deleted.await.unwrap();
    inbox.save(&event(1, "E2")).await.unwrap();
    handler.wait_for(2).await;

    broker.js.delete_stream(STREAM).await.unwrap();
    let saved = async || inbox.save(&event(1, "E3")).await.is_ok();
    until("the stream is back", saved).await;
    handler.wait_for(3).await;
    assert_eq!(handler.seen(), ["E1", "E2", "E3"]);
    replica.stop().await;
}

/// Where the broker sends questions about the consumer in the test below.
const DIVERTED: &str = "harnx.test.consumer_info";

/// Only a recovering cluster leaves a consumer behind like this. The test gives its answer for it,
/// and pauses the consumer so that it delivers as little as the real one.
#[tokio::test]
async fn a_consumer_past_the_end_of_the_stream_is_replaced() {
    let asked = format!("$JS.API.CONSUMER.INFO.{STREAM}.{CONSUMER}");
    let config = format!("mappings: {{ \"{asked}\": \"{DIVERTED}\" }}");
    let Some(broker) = Broker::with_config(&config).await else {
        return;
    };
    let timings = InboxTimings {
        consumer_check: Duration::from_millis(200),
        ..quick()
    };
    let inbox = broker.inbox(timings).await;
    let config = serde_json::json!({
        "stream_name": STREAM,
        "config": { "durable_name": CONSUMER, "ack_policy": "explicit", "max_deliver": -1 },
    });
    let create = format!("CONSUMER.CREATE.{STREAM}.{CONSUMER}");
    let mut info: serde_json::Value = broker.js.request(create, &config).await.unwrap();
    info["delivered"]["stream_seq"] = 1000.into();
    let stream = broker.js.get_stream(STREAM).await.unwrap();
    let hour = async_nats::datetime::add_std_duration(
        async_nats::datetime::now(),
        Duration::from_secs(3600),
    );
    stream
        .pause_consumer(CONSUMER, hour.unwrap())
        .await
        .unwrap();
    let client = broker.js.client();
    let mut questions = client.subscribe(DIVERTED).await.unwrap();
    client.flush().await.unwrap();
    let answering = tokio::spawn(async move {
        while let Some(question) = questions.next().await {
            let answer = info.to_string().into();
            client
                .publish(question.reply.unwrap(), answer)
                .await
                .unwrap();
        }
    });

    inbox.save(&event(1, "E1")).await.unwrap();
    let handler = Handler::instant();
    let replica = Replica::start(inbox, handler.clone());
    broker.wait_until_empty().await;
    assert_eq!(handler.seen(), ["E1"]);
    replica.stop().await;
    answering.abort();
}

/// As when the answer to the first try to remove it was lost. Nothing but the first delivery gets
/// to the second event in time.
#[tokio::test]
async fn an_event_that_is_gone_already_does_not_hold_up_the_next() {
    let Some(broker) = Broker::start().await else {
        return;
    };
    let handler = {
        let js = broker.js.clone();
        Handler::new(move |event| {
            let js = js.clone();
            async move {
                if event.event_id == "E1" {
                    let stream = js.get_stream(STREAM).await.unwrap();
                    stream.delete_message(1).await.unwrap();
                }
                Handled::Done
            }
        })
    };
    let inbox = broker.inbox(InboxTimings {
        busy_delay: Duration::from_secs(3600),
        retry_delay: Duration::from_secs(3600),
        ..quick()
    });
    let inbox = inbox.await;
    inbox.save(&event(1, "E1")).await.unwrap();
    inbox.save(&event(1, "E2")).await.unwrap();
    let replica = Replica::start(inbox, handler.clone());
    broker.wait_until_empty().await;
    assert_eq!(handler.seen(), ["E1", "E2"]);
    replica.stop().await;
}
