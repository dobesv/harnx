// SPDX-License-Identifier: MIT OR Apache-2.0

//! Handling the stored messages, by one replica and by several.

mod faults;
mod held_reads;
mod shutdown;
mod socket;
pub(super) mod support;

use async_nats::jetstream;
use harnx_slack_gateway::inbox::{
    Attempt, Handled, Inbox, InboxTimings, CONSUMER, MAX_THREADS_AT_ONCE, STREAM,
};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use support::{event, quick, Broker, Handler, Replica};
use tokio::sync::{Notify, Semaphore};

#[tokio::test]
async fn the_same_event_twice_is_handled_once() {
    let Some(broker) = Broker::start().await else {
        return;
    };
    let inbox = broker.inbox(quick()).await;
    inbox.save(&event(1, "E1")).await.unwrap();
    inbox.save(&event(1, "E1")).await.unwrap();

    let handler = Handler::instant();
    let replica = Replica::start(inbox.clone(), handler.clone());
    handler.wait_for(1).await;
    broker.wait_until_empty().await;
    inbox.save(&event(1, "E1")).await.unwrap();
    inbox.save(&event(1, "E2")).await.unwrap();
    handler.wait_for(2).await;

    assert_eq!(handler.seen(), ["E1", "E2"]);
    replica.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_workers_handle_one_thread_in_order() {
    let Some(broker) = Broker::start().await else {
        return;
    };
    let running = Arc::new(AtomicUsize::new(0));
    let overlapped = Arc::new(AtomicBool::new(false));
    let handler = {
        let overlapped = overlapped.clone();
        Handler::new(move |_| {
            let (running, overlapped) = (running.clone(), overlapped.clone());
            async move {
                if running.fetch_add(1, Ordering::SeqCst) > 0 {
                    overlapped.store(true, Ordering::SeqCst);
                }
                let delay = uuid::Uuid::new_v4().as_u128() % 40;
                tokio::time::sleep(Duration::from_millis(delay as u64)).await;
                running.fetch_sub(1, Ordering::SeqCst);
                Handled::Done
            }
        })
    };
    let ids: Vec<_> = (1..=10).map(|number| format!("E{number}")).collect();
    let inbox = broker.inbox(quick()).await;
    for id in &ids[..5] {
        inbox.save(&event(1, id)).await.unwrap();
    }
    let replicas = [
        Replica::start(broker.inbox(quick()).await, handler.clone()),
        Replica::start(broker.inbox(quick()).await, handler.clone()),
    ];
    for id in &ids[5..] {
        inbox.save(&event(1, id)).await.unwrap();
    }
    broker.wait_until_empty().await;

    assert_eq!(handler.seen(), ids);
    assert!(!overlapped.load(Ordering::SeqCst));
    for replica in replicas {
        replica.stop().await;
    }
}

#[tokio::test]
async fn threads_do_not_wait_for_each_other() {
    let Some(broker) = Broker::start().await else {
        return;
    };
    let second_done = Arc::new(Notify::new());
    let handler = Handler::new(move |event| {
        let second_done = second_done.clone();
        async move {
            match event.event_id.as_str() {
                "E1" => second_done.notified().await,
                _ => second_done.notify_one(),
            }
            Handled::Done
        }
    });
    let inbox = broker.inbox(quick()).await;
    inbox.save(&event(1, "E1")).await.unwrap();
    inbox.save(&event(2, "E2")).await.unwrap();

    let replica = Replica::start(inbox, handler.clone());
    broker.wait_until_empty().await;
    assert_eq!(handler.seen().len(), 2);
    replica.stop().await;
}

/// The rest stays with NATS, where another replica can get it.
#[tokio::test]
async fn a_replica_takes_no_more_threads_than_it_has_places_for() {
    let Some(broker) = Broker::start().await else {
        return;
    };
    let places = MAX_THREADS_AT_ONCE as u32;
    let release = Arc::new(Semaphore::new(0));
    let handler = {
        let release = release.clone();
        Handler::new(move |_| {
            let release = release.clone();
            async move {
                release.acquire().await.unwrap().forget();
                Handled::Done
            }
        })
    };
    let inbox = broker.inbox(quick()).await;
    for thread in 0..places + 2 {
        let id = format!("E{thread}");
        inbox.save(&event(thread, &id)).await.unwrap();
    }
    let replica = Replica::start(inbox, handler.clone());
    handler.wait_for(MAX_THREADS_AT_ONCE).await;

    let consumer: jetstream::consumer::PullConsumer = broker
        .js
        .get_consumer_from_stream(CONSUMER, STREAM)
        .await
        .unwrap();
    let info = consumer.get_info().await.unwrap();
    assert_eq!(info.num_ack_pending, MAX_THREADS_AT_ONCE);
    assert_eq!(info.num_pending, 2);

    release.add_permits(MAX_THREADS_AT_ONCE + 2);
    broker.wait_until_empty().await;
    assert_eq!(handler.seen().len(), MAX_THREADS_AT_ONCE + 2);
    replica.stop().await;
}

#[tokio::test]
async fn retry_keeps_the_event_at_the_front() {
    let Some(broker) = Broker::start().await else {
        return;
    };
    let tries = AtomicUsize::new(0);
    let handler = Handler::new(move |event| {
        let retry = event.event_id == "E1" && tries.fetch_add(1, Ordering::SeqCst) < 2;
        async move {
            if retry {
                Handled::Retry
            } else {
                Handled::Done
            }
        }
    });
    let inbox = broker.inbox(quick()).await;
    inbox.save(&event(1, "E1")).await.unwrap();
    inbox.save(&event(1, "E2")).await.unwrap();

    let replica = Replica::start(inbox, handler.clone());
    broker.wait_until_empty().await;
    assert_eq!(handler.seen(), ["E1", "E1", "E1", "E2"]);
    replica.stop().await;
}

#[tokio::test]
async fn an_old_event_gets_a_last_attempt_and_is_then_removed() {
    let Some(broker) = Broker::start().await else {
        return;
    };
    let handler = Handler::new(|_| async { Handled::Retry });
    let timings = InboxTimings {
        last_attempt_age: Duration::from_secs(3),
        ..quick()
    };
    let inbox = broker.inbox(timings).await;
    let replica = Replica::start(inbox.clone(), handler.clone());
    inbox.save(&event(1, "E1")).await.unwrap();
    handler.wait_for(1).await;
    broker.wait_until_empty().await;
    replica.stop().await;

    let attempts = handler.attempts();
    let (last, earlier) = attempts.split_last().unwrap();
    assert_eq!(last.1, Attempt::Last);
    assert!(!earlier.is_empty());
    assert!(earlier
        .iter()
        .all(|(_, attempt)| *attempt == Attempt::Normal));
}

#[tokio::test]
async fn an_unreadable_event_is_removed() {
    let Some(broker) = Broker::start().await else {
        return;
    };
    let inbox = broker.inbox(quick()).await;
    let subject = "harnx.slack_events.D1.1700000000-000001";
    let published = broker.js.publish(subject, r#"{"event_id":7}"#.into()).await;
    published.unwrap().await.unwrap();
    inbox.save(&event(1, "E2")).await.unwrap();

    let handler = Handler::instant();
    let replica = Replica::start(inbox, handler.clone());
    broker.wait_until_empty().await;
    assert_eq!(handler.seen(), ["E2"]);
    replica.stop().await;
}

/// A stream that keeps one message per thread would lose the others.
#[tokio::test]
async fn a_stream_with_other_settings_is_refused() {
    let Some(broker) = Broker::start().await else {
        return;
    };
    let config = jetstream::stream::Config {
        name: STREAM.into(),
        subjects: vec!["harnx.slack_events.*.*".into()],
        max_messages_per_subject: 1,
        ..Default::default()
    };
    broker.js.create_stream(config).await.unwrap();
    let error = Inbox::open(&broker.js, 1).await.err().unwrap();
    let error = format!("{error:#}");
    assert!(error.contains("max_messages_per_subject 1"), "{error}");
}

/// The number of copies can be raised by hand, or by setting it for a new cluster.
#[tokio::test]
async fn an_existing_stream_is_used_as_it_is() {
    let Some(broker) = Broker::start().await else {
        return;
    };
    let config = jetstream::stream::Config {
        name: STREAM.into(),
        subjects: vec!["harnx.slack_events.*.*".into()],
        max_age: Duration::from_secs(3600),
        ..Default::default()
    };
    broker.js.create_stream(config).await.unwrap();
    let inbox = broker.inbox(quick()).await;
    inbox.save(&event(1, "E1")).await.unwrap();
    assert_eq!(broker.stored().await, 1);
}
