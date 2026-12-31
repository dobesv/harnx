// SPDX-License-Identifier: MIT OR Apache-2.0

//! Stopping one replica while another can go on.

use super::support::{event, open_inbox, quick, Broker, Handler, Replica};
use futures_util::StreamExt;
use harnx_slack_gateway::inbox::{run_inbox, Handled, InboxTimings};
use std::{sync::Arc, task::Poll, time::Duration};
use tokio::{sync::Notify, time::Instant};
use tokio_util::sync::CancellationToken;

/// How soon the other replica must have the thread. Without a goodbye it would take 30 s.
const HAND_OVER: Duration = Duration::from_secs(15);

/// Tokio looks at the main future again after 61 tasks, long before all of these had a turn.
const BUSY_TASKS: usize = 500;

#[tokio::test]
async fn shutdown_finishes_the_running_event_and_leaves_the_rest() {
    let Some(broker) = Broker::start().await else {
        return;
    };
    let release = Arc::new(Notify::new());
    let handler = {
        let release = release.clone();
        Handler::new(move |_| {
            let release = release.clone();
            async move {
                release.notified().await;
                Handled::Done
            }
        })
    };
    let inbox = broker.inbox(quick()).await;
    inbox.save(&event(1, "E1")).await.unwrap();
    inbox.save(&event(1, "E2")).await.unwrap();
    let replica = Replica::start(inbox, handler.clone());
    handler.wait_for(1).await;

    replica.begin_shutdown();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!replica.has_stopped(), "it didn't wait for the handler");
    release.notify_one();
    replica.stop().await;
    assert_eq!(handler.seen(), ["E1"]);
    assert_eq!(broker.stored().await, 1);

    let started = Instant::now();
    let next = Handler::instant();
    let replica = Replica::start(broker.inbox(quick()).await, next.clone());
    broker.wait_until_empty().await;
    assert_eq!(next.seen(), ["E2"]);
    assert!(started.elapsed() < HAND_OVER, "{:?}", started.elapsed());
    replica.stop().await;
}

#[tokio::test]
async fn shutdown_drops_a_handler_that_takes_too_long() {
    let Some(broker) = Broker::start().await else {
        return;
    };
    let timings = InboxTimings {
        shutdown: Duration::from_millis(200),
        ..quick()
    };
    let inbox = broker.inbox(timings).await;
    inbox.save(&event(1, "E1")).await.unwrap();
    let stuck = Handler::new(|_| std::future::pending::<Handled>());
    let replica = Replica::start(inbox, stuck.clone());
    stuck.wait_for(1).await;
    let started = Instant::now();
    replica.stop().await;

    let next = Handler::instant();
    let replica = Replica::start(broker.inbox(quick()).await, next.clone());
    broker.wait_until_empty().await;
    assert_eq!(next.seen(), ["E1"]);
    assert!(started.elapsed() < HAND_OVER, "{:?}", started.elapsed());
    replica.stop().await;
}

/// Without the last flush the answer stays behind in the process, and the thread waits 30 s.
#[tokio::test]
async fn nats_hears_what_is_left_when_the_process_ends_at_once() {
    let Some(broker) = Broker::start().await else {
        return;
    };
    let client = broker.js.client();
    let mut answers = client.subscribe("$JS.ACK.>").await.unwrap();
    client.flush().await.unwrap();
    let inbox = broker.inbox(quick()).await;
    inbox.save(&event(1, "E1")).await.unwrap();

    let url = broker.server.url().to_owned();
    let process = std::thread::spawn(move || run_and_leave_one_event(&url));
    let process = tokio::task::spawn_blocking(|| process.join().unwrap());
    process.await.unwrap();

    let answer = tokio::time::timeout(HAND_OVER, answers.next()).await;
    let answer = answer.expect("NATS got no answer").unwrap();
    assert!(answer.payload.starts_with(b"-NAK"), "{answer:?}");
}

/// Run a replica that is told to stop while it handles an event, in a runtime that ends when it
/// returns. The runtime is so busy that it does so before the connection sends what is queued.
fn run_and_leave_one_event(url: &str) {
    let mut runtime = tokio::runtime::Builder::new_current_thread();
    let runtime = runtime.enable_all().build().unwrap();
    runtime.block_on(async {
        let timings = InboxTimings {
            shutdown: Duration::from_millis(100),
            ..quick()
        };
        let inbox = open_inbox(url, timings).await;
        let shutdown = CancellationToken::new();
        let handler = {
            let shutdown = shutdown.clone();
            Handler::new(move |_| {
                shutdown.cancel();
                std::future::pending()
            })
        };
        for _ in 0..BUSY_TASKS {
            // Tokio's own way to yield would let the others go first.
            tokio::spawn(std::future::poll_fn(|context| {
                context.waker().wake_by_ref();
                Poll::<()>::Pending
            }));
        }
        run_inbox(inbox, handler, shutdown).await.unwrap();
    });
}
